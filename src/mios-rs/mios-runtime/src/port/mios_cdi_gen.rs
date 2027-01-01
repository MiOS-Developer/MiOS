// AI-hint: Generates CDI specs for GPUs whose host driver is bound now, and replaces or removes only the spec files it recorded as its own.
// AI-related: usr/libexec/mios/mios-cdi-gen, src/mios-rs/mios-tests/src/audio_video_gpu/cdi.rs, automation/22-akmod-guards.sh, usr/libexec/mios/mios-egpu-hotplug, usr/share/mios/mios.toml [gpu.cdi.scope]
use crate::support::{at, quiet_pipe, run, Json, Outcome};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{ErrorKind, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

pub const TOOLS: &[crate::Tool] = &[("mios-cdi-gen", main)];

const USAGE: &str = "usage: mios-cdi-gen [-h] [--output-dir OUTPUT_DIR]
                    [--vendor {auto,nvidia,amd,intel,all}] [--dry-run]
                    [--json] [--check-nvidia-owner]
";
const HELP: &str = "
Generate CDI for probed, host-bound GPU devices

options:
  -h, --help            show this help message and exit
  --output-dir OUTPUT_DIR
                        Destination directory for CDI specifications
  --vendor {auto,nvidia,amd,intel,all}
  --dry-run             Inspect hardware and preview specs without writing
                        files
  --json                Output summary in JSON format
  --check-nvidia-owner  Check current host NVIDIA ownership without generating
                        or writing CDI
";
const OWNER: &str = "mios-cdi-gen";
const VENDORS: [&str; 3] = ["nvidia", "amd", "intel"];
const LEGACY: &str = "nvidia.json";
/// Refused whatever the configuration says; [gpu.cdi.scope] may only add to these.
const DENIED_NODES: [&str; 4] = ["/dev/mem", "/dev/kmem", "/dev/port", "/dev/nvram"];
const DENIED_PREFIXES: [&str; 3] = ["/sys/", "/proc/", "/dev/mem/"];

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn rows<'a>(edit: &'a Json, key: &str) -> &'a [Json] {
    match edit.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

/// The host side of a device node: hostPath, or path when that is empty.
fn node_path(node: &Json) -> Option<&str> {
    match node.get("hostPath") {
        None | Some(Json::Null) => node.get("path")?.as_str(),
        Some(Json::Str(path)) if path.is_empty() => node.get("path")?.as_str(),
        Some(path) => path.as_str(),
    }
}

struct Scope {
    permissions: String,
    map_ownership: bool,
    denied_nodes: Vec<String>,
    denied_prefixes: Vec<String>,
}

/// [gpu.cdi.scope] merged key by key, the last layer winning; an unreadable layer is skipped.
fn scope(layers: &[PathBuf]) -> Scope {
    let mut merged = toml::Table::new();
    for layer in layers {
        let parsed = fs::read_to_string(layer)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .map(toml::Value::Table);
        if let Some(table) = parsed
            .as_ref()
            .and_then(|root| at(root, "gpu.cdi.scope")?.as_table())
        {
            merged.extend(table.clone());
        }
    }
    let denied = |key: &str, floor: &[&str]| {
        let added = merged.get(key).and_then(toml::Value::as_array);
        let added = added.into_iter().flatten().filter_map(toml::Value::as_str);
        floor.iter().copied().chain(added).map(Into::into).collect()
    };
    Scope {
        permissions: merged
            .get("permissions")
            .and_then(toml::Value::as_str)
            .filter(|value| ["r", "w", "rw", "rwm"].contains(value))
            .unwrap_or("rw")
            .into(),
        map_ownership: merged.get("map_ownership") != Some(&toml::Value::Boolean(false)),
        denied_nodes: denied("denied_nodes", &DENIED_NODES),
        denied_prefixes: denied("denied_prefixes", &DENIED_PREFIXES),
    }
}

fn layers() -> Vec<PathBuf> {
    match std::env::var_os("MIOS_CDI_GEN_TOML").filter(|value| !value.is_empty()) {
        Some(value) => std::env::split_paths(&value).collect(),
        None => vec![
            "/usr/share/mios/mios.toml".into(),
            "/etc/mios/mios.toml".into(),
            std::env::home_dir()
                .unwrap_or_default()
                .join(".config/mios/mios.toml"),
        ],
    }
}

/// Collapse `.`, `..` and repeated slashes without touching the filesystem.
fn normal(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

impl Scope {
    /// Refuse a spec that exposes memory devices or raw sysfs/procfs paths.
    fn check(&self, spec: &Json) -> Outcome<()> {
        let edits = rows(spec, "devices").iter().chain([spec]);
        for edit in edits.filter_map(|holder| holder.get("containerEdits")) {
            let nodes = rows(edit, "deviceNodes").iter().map(node_path);
            let mounts = rows(edit, "mounts").iter();
            for path in nodes.chain(mounts.map(|mount| mount.get("hostPath")?.as_str())) {
                let path = path.ok_or("CDI scope violation: refusing an unnamed host path")?;
                let plain = normal(path);
                let inside = format!("{plain}/");
                if self.denied_nodes.contains(&plain)
                    || self.denied_prefixes.iter().any(|p| inside.starts_with(p))
                {
                    return Err(format!("CDI scope violation: refusing host path '{path}'").into());
                }
            }
        }
        Ok(())
    }
}

#[derive(PartialEq)]
struct Nvidia {
    common: Vec<&'static str>,
    /// Driver minor to its device node and PCI address.
    instances: BTreeMap<String, (String, String)>,
    wsl: bool,
}

#[derive(PartialEq)]
struct Render {
    node: String,
    card: Option<String>,
}

struct Host {
    /// Prefix of /dev, /sys and /proc: MIOS_CDI_GEN_ROOT, which only tests set.
    root: String,
    toolkit: String,
    scope: Scope,
    /// The only user whose lock, ledger and specs are trusted.
    uid: u32,
}

impl Host {
    fn at(&self, path: &str) -> String {
        format!("{}{path}", self.root)
    }
    fn read(&self, path: &str) -> String {
        let text = fs::read_to_string(self.at(path)).unwrap_or_default();
        text.trim().to_ascii_lowercase()
    }
    fn is_character(&self, path: &str) -> bool {
        fs::metadata(self.at(path)).is_ok_and(|info| info.file_type().is_char_device())
    }
    fn driver(&self, device: &str) -> String {
        fs::read_link(self.at(device) + "/driver")
            .ok()
            .and_then(|link| Some(link.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_default()
    }
    /// Sorted names in `dir` that start with `prefix`.
    fn names(&self, dir: &str, prefix: &str) -> BTreeSet<String> {
        let entries = fs::read_dir(self.at(dir)).into_iter().flatten().flatten();
        entries
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with(prefix))
            .collect()
    }

    fn nvidia_pci(&self) -> Vec<String> {
        let bus = "/sys/bus/pci/devices";
        let mut found: Vec<_> = self.names(bus, "").into_iter().collect();
        found.retain(|address| {
            let device = format!("{bus}/{address}");
            self.read(&format!("{device}/vendor")) == "0x10de"
                && self.read(&format!("{device}/class")).starts_with("0x03")
                && self.driver(&device) == "nvidia"
        });
        found
    }

    /// Nodes may not exist yet right after a driver bind, so the binding alone counts.
    /// WSL has no NVIDIA PCI binding; there the dxg device is the evidence.
    fn nvidia_owned(&self) -> bool {
        !self.nvidia_pci().is_empty() || self.is_character("/dev/dxg")
    }

    fn nvidia(&self) -> Nvidia {
        let mut common = vec![
            "/dev/nvidiactl",
            "/dev/nvidia-uvm",
            "/dev/nvidia-uvm-tools",
            "/dev/nvidia-modeset",
        ];
        common.retain(|path| self.is_character(path));
        let mut instances = BTreeMap::new();
        for address in self.nvidia_pci() {
            let info = self.read(&format!("/proc/driver/nvidia/gpus/{address}/information"));
            let minor = info
                .lines()
                .filter_map(|line| line.strip_prefix("device minor:"))
                .map(str::trim)
                .find(|minor| is_number(minor));
            let Some(minor) = minor else { continue };
            let path = format!("/dev/nvidia{minor}");
            if common.contains(&"/dev/nvidiactl") && self.is_character(&path) {
                instances.insert(minor.to_owned(), (path, address));
            }
        }
        Nvidia {
            common,
            instances,
            wsl: self.is_character("/dev/dxg"),
        }
    }

    fn render(&self, vendor: &str) -> Vec<Render> {
        let (id, drivers): (_, &[&str]) = match vendor {
            "amd" => ("0x1002", &["amdgpu"]),
            _ => ("0x8086", &["i915", "xe"]),
        };
        let mut found = Vec::new();
        for name in self.names("/dev/dri", "renderD") {
            let node = format!("/dev/dri/{name}");
            let device = format!("/sys/class/drm/{name}/device");
            if !name["renderD".len()..].starts_with(|c: char| c.is_ascii_digit())
                || !self.is_character(&node)
                || self.read(&format!("{device}/vendor")) != id
                || !drivers.contains(&self.driver(&device).as_str())
            {
                continue;
            }
            let cards = self.names(&format!("{device}/drm"), "card").into_iter();
            let card = cards
                .map(|card| format!("/dev/dri/{card}"))
                .find(|card| self.is_character(card));
            found.push(Render { node, card });
        }
        found
    }

    /// The official toolkit's spec, unchanged, once it is proven to name exactly the probed hardware.
    fn nvidia_spec(&self) -> Outcome<Json> {
        let probed = self.nvidia();
        if probed.instances.is_empty() && !probed.wsl {
            return Ok(spec("nvidia", Vec::new()));
        }
        // The empty --output overrides NVIDIA_CTK_CDI_OUTPUT_FILE_PATH, which would write a file.
        let mode = if probed.instances.is_empty() {
            "--mode=wsl"
        } else {
            "--mode=nvml"
        };
        let command = [
            self.toolkit.as_str(),
            "cdi",
            "generate",
            "--format=json",
            "--output=",
            mode,
            "--device-id=all",
        ];
        let done = run(&command, None, None).map_err(|error| match error.kind() {
            ErrorKind::NotFound | ErrorKind::PermissionDenied => {
                "NVIDIA hardware is host-bound but nvidia-ctk is unavailable".into()
            }
            _ => format!("nvidia-ctk: {error}"),
        })?;
        if done.code != 0 {
            let reason = String::from_utf8_lossy(&done.stderr);
            return Err(format!("nvidia-ctk CDI generation failed: {}", reason.trim()).into());
        }
        let spec = std::str::from_utf8(&done.stdout)
            .map_err(Into::into)
            .and_then(Json::parse)
            .map_err(|_| "nvidia-ctk returned invalid CDI JSON")?;
        self.verify(&spec, &probed)?;
        // Binding may have changed while the toolkit inspected the driver.
        if self.nvidia() != probed {
            return Err("NVIDIA ownership changed during CDI generation".into());
        }
        Ok(spec)
    }

    fn verify(&self, spec: &Json, probed: &Nvidia) -> Outcome<()> {
        let named = |value: &Json, key: &str| {
            let name = value.get(key).and_then(Json::as_str);
            name.is_some_and(|name| !name.is_empty())
        };
        if spec.get("kind").and_then(Json::as_str) != Some("nvidia.com/gpu")
            || !named(spec, "cdiVersion")
        {
            return Err("nvidia-ctk returned an unexpected CDI kind".into());
        }
        let devices = rows(spec, "devices");
        if devices.is_empty() {
            return Err("nvidia-ctk returned no NVIDIA CDI devices".into());
        }
        if !devices.iter().all(|device| named(device, "name")) {
            return Err("nvidia-ctk returned an invalid CDI device".into());
        }
        let edits: Vec<_> = [spec]
            .into_iter()
            .chain(devices)
            .filter_map(|holder| holder.get("containerEdits"))
            .collect();
        for edit in &edits {
            if !matches!(edit, Json::Dict(_)) {
                return Err("nvidia-ctk returned invalid container edits".into());
            }
            for key in ["mounts", "hooks", "deviceNodes"] {
                if !matches!(edit.get(key), None | Some(Json::List(_))) {
                    return Err(format!("nvidia-ctk returned invalid {key}").into());
                }
            }
        }
        let all = |key| edits.iter().flat_map(move |edit| rows(edit, key));
        if all("mounts").next().is_none() || all("hooks").next().is_none() {
            return Err("nvidia-ctk CDI is missing driver mounts or runtime hooks".into());
        }
        let absolute = |row: &Json, key: &str, test: fn(&Path) -> bool| {
            let path = row.get(key).and_then(Json::as_str).map(Path::new);
            path.is_some_and(|path| path.is_absolute() && test(path))
        };
        if !all("mounts").all(|mount| absolute(mount, "hostPath", Path::exists)) {
            return Err("nvidia-ctk CDI refers to a missing driver mount".into());
        }
        if !all("hooks").all(|hook| absolute(hook, "path", is_program)) {
            return Err("nvidia-ctk CDI refers to an unavailable runtime hook".into());
        }
        let mut nodes = BTreeSet::new();
        for node in all("deviceNodes") {
            let path = node_path(node).ok_or("nvidia-ctk CDI has an invalid device node")?;
            if !path.starts_with('/') || !self.is_character(path) {
                return Err(format!(
                    "nvidia-ctk CDI refers to an unavailable character device: {path}"
                )
                .into());
            }
            nodes.insert(path);
        }
        if ["/dev/nvidiactl", "/dev/nvidia-uvm"]
            .iter()
            .any(|path| probed.common.contains(path) && !nodes.contains(path))
        {
            return Err("nvidia-ctk CDI omits a required NVIDIA control device".into());
        }
        let mut known: BTreeSet<_> = probed.instances.values().map(|i| i.0.as_str()).collect();
        if probed.wsl {
            known.insert("/dev/dxg");
        }
        if !known.is_subset(&nodes) {
            return Err("nvidia-ctk CDI does not identify every probed NVIDIA device".into());
        }
        if nodes.difference(&known).any(|path| {
            let minor = path.strip_prefix("/dev/nvidia");
            minor.is_some_and(is_number)
        }) {
            return Err("nvidia-ctk CDI advertises an unprobed NVIDIA device".into());
        }
        Ok(())
    }

    fn render_spec(&self, vendor: &str) -> Outcome<Json> {
        let probed = self.render(vendor);
        let kfd = (vendor == "amd" && self.is_character("/dev/kfd")).then_some("/dev/kfd");
        let (mut devices, mut all) = (Vec::new(), Vec::new());
        let device = |name: String, nodes: Vec<Json>| {
            let edits = dict([("deviceNodes", Json::List(nodes))]);
            dict([("name", text(name)), ("containerEdits", edits)])
        };
        for (index, gpu) in probed.iter().enumerate() {
            let paths = [Some(gpu.node.as_str()), gpu.card.as_deref(), kfd];
            let nodes: Vec<_> = paths
                .into_iter()
                .flatten()
                .map(|path| self.scoped_node(path))
                .collect::<Outcome<_>>()?;
            for node in &nodes {
                if !all.contains(node) {
                    all.push(node.clone());
                }
            }
            devices.push(device(index.to_string(), nodes));
        }
        if self.render(vendor) != probed {
            return Err("DRM ownership changed during CDI generation".into());
        }
        if !all.is_empty() {
            devices.push(device("all".into(), all));
        }
        Ok(spec(vendor, devices))
    }

    fn scoped_node(&self, path: &str) -> Outcome<Json> {
        let info = fs::metadata(self.at(path))
            .ok()
            .filter(|info| info.file_type().is_char_device())
            .ok_or("DRM ownership changed during CDI generation")?;
        let mut node = vec![
            ("path".into(), text(path)),
            ("type".into(), text("c")),
            ("major".into(), Json::Int(libc::major(info.rdev()).into())),
            ("minor".into(), Json::Int(libc::minor(info.rdev()).into())),
            ("permissions".into(), text(&self.scope.permissions)),
        ];
        if self.scope.map_ownership {
            node.push(("uid".into(), Json::Int(info.uid().into())));
            node.push(("gid".into(), Json::Int(info.gid().into())));
        }
        Ok(Json::Dict(node))
    }
}

fn is_number(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn is_program(path: &Path) -> bool {
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `name` is a NUL-terminated string that outlives the call.
    path.is_file() && unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0
}

fn spec(vendor: &str, devices: Vec<Json>) -> Json {
    dict([
        ("cdiVersion", text("0.6.0")),
        ("kind", text(format!("{vendor}.com/gpu"))),
        ("devices", Json::List(devices)),
    ])
}

/// The names the upstream refresh service and [gpu.cdi.nvidia] use.
fn filename(vendor: &str) -> &'static str {
    match vendor {
        "nvidia" => "nvidia.yaml",
        "amd" => "amd.json",
        _ => "intel.json",
    }
}

fn present(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

fn remove(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// The bytes of a regular file that `uid` owns; a link is refused, not followed.
fn read_owned(path: &Path, what: &str, uid: u32) -> Outcome<Vec<u8>> {
    let info = path.symlink_metadata()?;
    if !info.is_file() {
        return Err(format!("refusing non-regular {what}: {}", path.display()).into());
    }
    if info.uid() != uid {
        return Err(format!("refusing foreign-owned {what}: {}", path.display()).into());
    }
    Ok(fs::read(path)?)
}

fn digest(path: &Path, uid: u32) -> Outcome<String> {
    let bytes = read_owned(path, "CDI target", uid)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn publish(dir: &Path, name: &str, spec: &Json) -> Outcome<()> {
    let target = dir.join(name);
    if target.is_symlink() {
        return Err(format!("refusing linked CDI target: {}", target.display()).into());
    }
    let mut file = tempfile::Builder::new()
        .prefix(".mios-cdi-")
        .tempfile_in(dir)?;
    file.write_all(spec.pretty(2, false, true).as_bytes())?;
    file.write_all(b"\n")?;
    let handle = file.as_file();
    handle.sync_all()?;
    handle.set_permissions(fs::Permissions::from_mode(0o644))?;
    file.persist(target)?;
    Ok(())
}

/// The digest of every file this tool published, by name.
fn load_state(path: &Path, uid: u32) -> Outcome<BTreeMap<String, String>> {
    if !present(path) {
        return Ok(BTreeMap::new());
    }
    let bytes = read_owned(path, "CDI ownership state", uid)?;
    let state = Json::parse(std::str::from_utf8(&bytes)?)?;
    let ours = state.get("owner").and_then(Json::as_str) == Some(OWNER)
        && state.get("version") == Some(&Json::Int(1));
    let files = match state.get("files") {
        Some(Json::Dict(files)) if ours => files.iter(),
        _ => return Err(unrecognized(path)),
    };
    files
        .map(|(name, digest)| {
            let digest = digest.as_str().filter(|digest| {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
            let known = name == LEGACY || VENDORS.iter().any(|vendor| filename(vendor) == name);
            match digest {
                Some(digest) if known => Ok((name.clone(), digest.to_owned())),
                _ => Err(unrecognized(path)),
            }
        })
        .collect()
}

fn unrecognized(path: &Path) -> Box<dyn std::error::Error + Send + Sync> {
    format!("unrecognized CDI ownership state: {}", path.display()).into()
}

/// Publish the generated specs and retire the others, touching only unchanged files recorded in the state.
fn reconcile(
    dir: &Path,
    selected: &[&'static str],
    generated: &[(&'static str, Json)],
    uid: u32,
) -> Outcome<Vec<Json>> {
    if generated.is_empty() && !dir.exists() {
        return Ok(Vec::new());
    }
    let named = |error| format!("{}: {error}", dir.display());
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(dir)
        .and_then(|()| dir.metadata())
        .map_err(named)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(".mios-cdi-lock"))
        .map_err(named)?;
    let info = lock.metadata()?;
    if !info.is_file() || info.uid() != uid {
        return Err("CDI lock must be a regular file owned by the current user".into());
    }
    lock.lock()?;
    let state_name = ".mios-cdi-state";
    let mut files = load_state(&dir.join(state_name), uid)?;
    // Every affected file is checked before any changes: an unrecorded or edited one needs a person.
    for vendor in selected {
        for name in [filename(vendor), LEGACY] {
            let target = dir.join(name);
            if (name == LEGACY && *vendor != "nvidia") || !present(&target) {
                continue;
            }
            let refusal = match files.get(name) {
                None => "refusing unmanaged",
                Some(recorded) if digest(&target, uid)? != *recorded => "preserving modified",
                _ => continue,
            };
            return Err(format!("{refusal} CDI target: {}", target.display()).into());
        }
    }
    let mut published = Vec::new();
    for vendor in selected {
        let name = filename(vendor);
        let target = dir.join(name);
        if let Some((_, spec)) = generated.iter().find(|row| row.0 == *vendor) {
            publish(dir, name, spec)?;
            files.insert(name.into(), digest(&target, uid)?);
            published.push(text(target.to_string_lossy()));
        } else {
            remove(&target)?;
            files.remove(name);
        }
        if *vendor == "nvidia" {
            remove(&dir.join(LEGACY))?;
            files.remove(LEGACY);
        }
    }
    let files = files.into_iter().map(|(name, sum)| (name, text(sum)));
    let state = dict([
        ("owner", text(OWNER)),
        ("version", Json::Int(1)),
        ("files", Json::Dict(files.collect())),
    ]);
    publish(dir, state_name, &state)?;
    Ok(published)
}

struct Options {
    output_dir: String,
    vendor: String,
    dry_run: bool,
    json: bool,
    check_owner: bool,
}

/// Err holds the exit status.
fn options(args: &[String]) -> Result<Options, i32> {
    let mut options = Options {
        output_dir: "/etc/cdi".into(),
        vendor: "auto".into(),
        dry_run: false,
        json: false,
        check_owner: false,
    };
    let fail = |message: String| {
        eprintln!("{USAGE}mios-cdi-gen: error: {message}");
        2
    };
    let mut unknown = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag @ ("--output-dir" | "--vendor"), value)) => (flag, Some(value)),
            _ => (arg.as_str(), None),
        };
        match flag {
            "-h" | "--help" => {
                print!("{USAGE}{HELP}");
                return Err(0);
            }
            "--dry-run" => options.dry_run = true,
            "--json" => options.json = true,
            "--check-nvidia-owner" => options.check_owner = true,
            "--output-dir" | "--vendor" => {
                let mut next = || args.next_if(|value| *value == "-" || !value.starts_with('-'));
                let value = inline
                    .or_else(|| next().map(String::as_str))
                    .ok_or_else(|| fail(format!("argument {flag}: expected one argument")))?;
                if flag == "--output-dir" {
                    options.output_dir = value.into();
                } else if ["auto", "all"].contains(&value) || VENDORS.contains(&value) {
                    options.vendor = value.into();
                } else {
                    return Err(fail(format!("argument --vendor: invalid choice: '{value}' (choose from 'auto', 'nvidia', 'amd', 'intel', 'all')")));
                }
            }
            _ => unknown.push(flag),
        }
    }
    if unknown.is_empty() {
        return Ok(options);
    }
    let unknown = unknown.join(" ");
    Err(fail(format!("unrecognized arguments: {unknown}")))
}

/// Probe, build and (unless a dry run) write; returns the exit status and the summary.
fn refresh(host: &Host, options: &Options) -> (i32, Json) {
    let every = ["auto", "all"].contains(&options.vendor.as_str());
    let mut selected = VENDORS.to_vec();
    selected.retain(|vendor| every || options.vendor == *vendor);
    let dir = Path::new(&options.output_dir);
    let (mut generated, mut specs) = (Vec::new(), Vec::new());
    let (mut unavailable, mut errors) = (Vec::new(), Vec::new());
    for vendor in selected.iter().copied() {
        let spec = match vendor {
            "nvidia" => host.nvidia_spec(),
            _ => host.render_spec(vendor),
        };
        match spec.and_then(|spec| host.scope.check(&spec).map(|()| spec)) {
            Err(error) => errors.push((vendor.into(), text(error.to_string()))),
            Ok(spec) => {
                let count = rows(&spec, "devices").len();
                if count == 0 {
                    let reason = "no matching host-bound character devices";
                    unavailable.push((vendor.into(), text(reason)));
                    continue;
                }
                let target = dir.join(filename(vendor));
                let summary = dict([
                    ("target", text(target.to_string_lossy())),
                    ("devices", Json::Int(count as i64)),
                    ("spec", spec.clone()),
                ]);
                specs.push((vendor.into(), summary));
                generated.push((vendor, spec));
            }
        }
    }
    let mut published = Vec::new();
    if !options.dry_run {
        match reconcile(dir, &selected, &generated, host.uid) {
            Ok(paths) => published = paths,
            Err(error) => errors.push(("output".into(), text(error.to_string()))),
        }
    }
    let (code, status) = if !errors.is_empty() {
        (1, "error")
    } else if !every && !unavailable.is_empty() {
        (1, "unavailable")
    } else {
        (0, "success")
    };
    let names = generated.iter().map(|row| text(row.0)).collect();
    let summary = dict([
        ("status", text(status)),
        ("dry_run", Json::Bool(options.dry_run)),
        ("output_dir", text(&options.output_dir)),
        ("generated", Json::List(names)),
        ("specs", Json::Dict(specs)),
        ("published", Json::List(published)),
        ("unavailable", Json::Dict(unavailable)),
        ("errors", Json::Dict(errors)),
    ]);
    (code, summary)
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let options = match options(args) {
        Ok(options) => options,
        Err(status) => return status,
    };
    let host = Host {
        root: std::env::var("MIOS_CDI_GEN_ROOT").unwrap_or_default(),
        toolkit: "nvidia-ctk".into(),
        scope: scope(&layers()),
        // SAFETY: geteuid has no preconditions and cannot fail.
        uid: unsafe { libc::geteuid() },
    };
    if options.check_owner {
        let owned = host.nvidia_owned();
        if options.json {
            let status = if owned { "available" } else { "unavailable" };
            let answer = dict([("host_owned", Json::Bool(owned)), ("status", text(status))]);
            println!("{}", answer.dumps(false, true));
        }
        return i32::from(!owned);
    }
    let (code, summary) = refresh(&host, &options);
    if options.json {
        println!("{}", summary.pretty(2, false, true));
        return code;
    }
    println!(
        "[cdi-gen] {}: {} available CDI spec(s) in {}",
        summary.get("status").and_then(Json::as_str).unwrap_or(""),
        rows(&summary, "generated").len(),
        options.output_dir
    );
    for key in ["unavailable", "errors"] {
        if let Some(Json::Dict(reasons)) = summary.get(key) {
            for (vendor, reason) in reasons {
                eprintln!("  {vendor}: {}", reason.as_str().unwrap_or(""));
            }
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A private /dev, /sys and /proc; links to /dev/null stand for device nodes.
    struct Fixture {
        host: Host,
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_str().unwrap().to_owned();
            let config = dir.path().join("mios.toml");
            let keys = "permissions = 'r'\nmap_ownership = false\ndenied_nodes = ['/dev/secret']";
            fs::write(&config, format!("[gpu.cdi.scope]\n{keys}\n")).unwrap();
            let host = Host {
                toolkit: format!("{root}/ctk"),
                root,
                scope: scope(&[config, "/nonexistent".into()]),
                uid: dir.path().metadata().unwrap().uid(),
            };
            Fixture { host, dir }
        }
        fn write(&self, path: &str, body: &str) {
            let path = self.host.at(path);
            fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
            remove(Path::new(&path)).unwrap();
            fs::write(path, body).unwrap();
        }
        fn link(&self, path: &str, to: &str) {
            let path = PathBuf::from(self.host.at(path));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            remove(&path).unwrap();
            symlink(to, path).unwrap();
        }
        fn amd(&self) {
            self.link("/dev/kfd", "/dev/null");
            self.render(0, "0x1002\n", "amdgpu");
        }
        fn render(&self, index: u32, vendor: &str, driver: &str) {
            let render = format!("renderD{}", 128 + index);
            let device = format!("/sys/class/drm/{render}/device");
            self.write(&format!("{device}/vendor"), vendor);
            self.write(&format!("{device}/drm/card{index}/x"), "");
            self.link(&format!("{device}/driver"), &format!("/x/{driver}"));
            self.link(&format!("/dev/dri/{render}"), "/dev/null");
            self.link(&format!("/dev/dri/card{index}"), "/dev/null");
        }
        /// An NVIDIA GPU at `address` with the driver bound.
        fn bind(&self, address: &str, class: &str, information: &str) {
            let device = format!("/sys/bus/pci/devices/{address}");
            self.write(&format!("{device}/vendor"), "0x10de\n");
            self.write(&format!("{device}/class"), class);
            self.link(&format!("{device}/driver"), "/x/nvidia");
            let path = format!("/proc/driver/nvidia/gpus/{address}/information");
            self.write(&path, information);
        }
        /// One bound GPU, and a toolkit that prints a spec for it plus `extra` device nodes.
        fn nvidia(&self, extra: &str) {
            let information = "Model: X\nDevice Minor: \t 0\n";
            self.bind("0000:01:00.0", "0x030000\n", information);
            for node in ["/dev/nvidia0", "/dev/nvidiactl"] {
                self.link(node, "/dev/null");
            }
            self.answer(&self.official(extra));
        }
        fn official(&self, extra: &str) -> String {
            let hook = &self.host.toolkit;
            let nodes =
                format!(r#"[{{"path":"/dev/nvidia0"}},{{"path":"/dev/nvidiactl"}}{extra}]"#);
            let edits = format!(
                r#"{{"deviceNodes":{nodes},"mounts":[{{"hostPath":"{hook}"}}],"hooks":[{{"path":"{hook}"}}]}}"#
            );
            format!(
                r#"{{"cdiVersion":"0.8.0","kind":"nvidia.com/gpu","x":1,"devices":[{{"name":"0"}}],"containerEdits":{edits}}}"#
            )
        }
        fn answer(&self, spec: &str) {
            self.tool(&format!("cat <<'E'\n{spec}\nE"));
        }
        /// The toolkit: notes its arguments, then runs `body`.
        fn tool(&self, body: &str) {
            let hook = &self.host.toolkit;
            // Written by a child: a descriptor held here could leak into a parallel fork and block the exec.
            let script = format!("#!/bin/sh\necho \"$*\" >\"$0.args\"\n{body}\n");
            let save = ["sh", "-c", "cat >\"$0\" && chmod 755 \"$0\"", hook];
            assert_eq!(run(&save, Some(script.as_bytes()), None).unwrap().code, 0);
        }
        fn out(&self, name: &str) -> PathBuf {
            self.dir.path().join("out").join(name)
        }
        fn refresh(&self, vendor: &str, dry_run: bool) -> (i32, Json) {
            let output_dir = self.out("").to_str().unwrap().to_owned();
            let options = Options {
                output_dir,
                vendor: vendor.into(),
                dry_run,
                json: true,
                check_owner: false,
            };
            refresh(&self.host, &options)
        }
        fn error(&self, vendor: &str, key: &str) -> String {
            let (code, summary) = self.refresh(vendor, false);
            assert_eq!(code, 1);
            let errors = summary.get("errors").and_then(|errors| errors.get(key));
            errors.and_then(Json::as_str).unwrap().to_owned()
        }
    }

    #[test]
    fn only_proven_hardware_is_published_and_only_own_files_are_touched() {
        let mut f = Fixture::new();
        let driver = "/sys/bus/pci/devices/0000:01:00.0/driver";
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();

        // A detached GPU loses its recorded spec, and the operator's file stays.
        f.nvidia("");
        assert!(f.host.nvidia_owned());
        assert_eq!(f.refresh("nvidia", true).0, 0);
        assert!(!f.out("").exists(), "a dry run wrote");
        assert_eq!(f.refresh("nvidia", false).0, 0);
        // The toolkit's own spec, unchanged, under its own name only.
        let compact = |spec: &str| Json::parse(spec).unwrap().compact(false, true);
        let toolkit = run(&[&f.host.toolkit], None, None).unwrap().stdout;
        assert_eq!(
            compact(&read(f.out("nvidia.yaml"))),
            compact(&String::from_utf8(toolkit).unwrap())
        );
        assert!(!f.out("nvidia.json").exists());
        fs::write(f.out("operator.json"), "keep").unwrap();
        f.link(driver, "/x/vfio-pci");
        assert!(!f.host.nvidia_owned());
        assert_eq!(f.refresh("nvidia", true).0, 1);
        assert!(f.out("nvidia.yaml").exists(), "a dry run removed");
        let (code, summary) = f.refresh("nvidia", false);
        assert_eq!(
            (code, summary.get("status")),
            (1, Some(&text("unavailable")))
        );
        assert!(!f.out("nvidia.yaml").exists() && f.out("operator.json").exists());

        // The AMD file and the state, byte for byte.
        f.amd();
        assert_eq!(f.refresh("all", false).0, 0);
        let nodes = ["/dev/dri/renderD128", "/dev/dri/card0", "/dev/kfd"].map(|path| {
            format!(r#"{{"path":"{path}","type":"c","major":1,"minor":3,"permissions":"r"}}"#)
        });
        let edits = format!(
            r#""containerEdits":{{"deviceNodes":[{}]}}"#,
            nodes.join(",")
        );
        assert_eq!(
            Json::parse(&read(f.out("amd.json")))
                .unwrap()
                .compact(false, true),
            format!(
                r#"{{"cdiVersion":"0.6.0","kind":"amd.com/gpu","devices":[{{"name":"0",{edits}}},{{"name":"all",{edits}}}]}}"#
            )
        );
        assert_eq!(f.out("amd.json").metadata().unwrap().mode() & 0o777, 0o644);
        assert_eq!(
            read(f.out(".mios-cdi-state")),
            "{\n  \"owner\": \"mios-cdi-gen\",\n  \"version\": 1,\n  \"files\": {\n    \"amd.json\": \"a024498ce89e923b48cab4dbe87907b1b7ba296125853cafcc9aa1edbf1fb2ee\"\n  }\n}\n"
        );

        // Edited, unrecorded, linked and foreign files are refused and kept.
        fs::write(f.out("amd.json"), "admin").unwrap();
        let output_error = |f: &Fixture, start: &str| {
            let error = f.error("amd", "output");
            assert!(error.starts_with(start), "{start}: {error}");
        };
        output_error(&f, "preserving modified");
        fs::remove_file(f.out(".mios-cdi-state")).unwrap();
        output_error(&f, "refusing unmanaged");
        f.link("/out/.mios-cdi-state", "amd.json");
        output_error(&f, "refusing non-regular");
        f.link("/out/.mios-cdi-lock", "amd.json");
        assert!(f.error("amd", "output").contains("symbolic links"));
        assert_eq!(read(f.out("amd.json")), "admin");

        for name in ["amd.json", ".mios-cdi-state", ".mios-cdi-lock"] {
            fs::remove_file(f.out(name)).unwrap();
        }
        let state = f.out(".mios-cdi-state");
        let ledger = r#"{"owner":"mios-cdi-gen","version":1,"files":{}}"#;
        fs::write(&state, ledger).unwrap();
        let mine = f.host.uid;
        assert!(load_state(&state, mine).is_ok());
        let error = load_state(&state, mine + 1).unwrap_err().to_string();
        assert!(error.starts_with("refusing foreign-owned"), "{error}");
        f.host.uid = mine + 1;
        let error = f.error("amd", "output");
        assert!(error.contains("owned by the current user"), "{error}");
        assert!(!f.out("amd.json").exists());
        assert_eq!(read(state), ledger);
        f.host.uid = mine;
        assert_eq!(f.refresh("amd", false).0, 0);
        assert!(f.out("amd.json").exists());

        // A plain file is no device node.
        fs::remove_file(f.host.at("/dev/dri/renderD128")).unwrap();
        f.write("/dev/dri/renderD128", "");
        assert_eq!(f.refresh("amd", false).0, 1);
        assert!(!f.out("amd.json").exists());

        // The toolkit's spec must name exactly the probed hardware.
        f.link("/dev/nvidia7", "/dev/null");
        f.link("/dev/secret", "/dev/null");
        fs::create_dir_all(f.host.at("/dev/x")).unwrap();
        for (extra, reason) in [
            (r#",{"path":"/dev/nvidia7"}"#, "advertises an unprobed"),
            (
                r#",{"path":"/dev/nvidia9"}"#,
                "unavailable character device",
            ),
            (r#",{"path":"/dev/x/../secret"}"#, "scope violation"),
            (r#",3"#, "invalid device node"),
            (",", "invalid CDI JSON"),
        ] {
            f.nvidia(extra);
            let error = f.error("nvidia", "nvidia");
            assert!(error.contains(reason), "{extra}: {error}");
        }
        fs::remove_file(&f.host.toolkit).unwrap();
        assert!(f.error("nvidia", "nvidia").ends_with("is unavailable"));
        // A toolkit that unbinds the GPU while it runs.
        f.nvidia("");
        let unbind = format!("echo \"rm '{}'\" >>\"$0\"", f.host.at(driver));
        let argv = ["sh", "-c", &unbind, &f.host.toolkit];
        assert_eq!(run(&argv, None, None).unwrap().code, 0);
        assert!(f.error("nvidia", "nvidia").contains("ownership changed"));
        f.nvidia("");
        f.bind("0000:02:00.0", "0x030200", "Device Minor: 1");
        f.link("/dev/nvidia1", "/dev/null");
        assert!(f.error("nvidia", "nvidia").contains("every probed"));
    }

    fn paths(spec: &Json) -> Vec<(String, Vec<String>)> {
        let owned = |value: Option<&str>| value.unwrap().to_owned();
        let nodes = |device: &Json| {
            let nodes = rows(device.get("containerEdits").unwrap(), "deviceNodes").iter();
            nodes.map(|node| owned(node_path(node))).collect()
        };
        let devices = rows(spec, "devices").iter();
        devices
            .map(|device| {
                let name = device.get("name").and_then(Json::as_str);
                (owned(name), nodes(device))
            })
            .collect()
    }

    #[test]
    fn a_gpu_counts_only_while_its_driver_and_nodes_prove_it() {
        type Change = fn(&Fixture);
        // What changes, whether the host owns the GPU, and the toolkit mode when a spec is offered.
        let cases: [(&str, Change, bool, Option<&str>); 10] = [
            ("bound", |_| (), true, Some("nvml")),
            (
                "given to a guest",
                |f| f.link("/sys/bus/pci/devices/0000:01:00.0/driver", "/x/vfio-pci"),
                false,
                None,
            ),
            (
                "its sound function",
                |f| f.write("/sys/bus/pci/devices/0000:01:00.0/class", "0x040300"),
                false,
                None,
            ),
            (
                "another vendor",
                |f| f.write("/sys/bus/pci/devices/0000:01:00.0/vendor", "0x1002"),
                false,
                None,
            ),
            (
                "bound before its nodes exist",
                |f| fs::remove_dir_all(f.host.at("/dev")).unwrap(),
                true,
                None,
            ),
            (
                "a file as node",
                |f| f.write("/dev/nvidia0", ""),
                true,
                None,
            ),
            (
                "no control node",
                |f| f.write("/dev/nvidiactl", ""),
                true,
                None,
            ),
            (
                "no minor",
                |f| {
                    let info = "/proc/driver/nvidia/gpus/0000:01:00.0/information";
                    f.write(info, "Device Minor: ?");
                },
                true,
                None,
            ),
            (
                "WSL",
                |f| {
                    f.write("/sys/bus/pci/devices/0000:01:00.0/vendor", "");
                    f.link("/dev/dxg", "/dev/null");
                    f.answer(
                        &f.official(r#",{"path":"/dev/dxg"}"#)
                            .replace("nvidia0", "dxg"),
                    );
                },
                true,
                Some("wsl"),
            ),
            (
                "a file as WSL node",
                |f| {
                    f.write("/sys/bus/pci/devices/0000:01:00.0/vendor", "");
                    f.write("/dev/dxg", "");
                },
                false,
                None,
            ),
        ];
        for (name, change, owned, mode) in cases {
            let f = Fixture::new();
            f.nvidia("");
            change(&f);
            assert_eq!(f.host.nvidia_owned(), owned, "{name}");
            let (code, summary) = f.refresh("nvidia", true);
            let args = fs::read_to_string(f.host.at("/ctk.args")).ok();
            let expected = mode.map(|mode| {
                format!("cdi generate --format=json --output= --mode={mode} --device-id=all\n")
            });
            assert_eq!(args, expected, "{name}");
            let status = if mode.is_some() {
                "success"
            } else {
                "unavailable"
            };
            assert_eq!(
                (code, summary.get("status")),
                (i32::from(mode.is_none()), Some(&text(status))),
                "{name}"
            );
        }

        // The toolkit's own spec is passed on unchanged, here with sparse minors and an ordinary extra node.
        let f = Fixture::new();
        f.nvidia("");
        f.bind("0000:02:00.0", "0x030200", "Device Minor: 3");
        f.link("/dev/nvidia3", "/dev/null");
        f.link("/dev/dri/renderD128", "/dev/null");
        let official = f.official(r#",{"path":"/dev/dri/renderD128"}"#).replace(
            r#"[{"name":"0"}]"#,
            r#"[{"name":"0"},{"name":"3","containerEdits":{"deviceNodes":[{"path":"/dev/nvidia3"}]}}]"#,
        );
        f.answer(&official);
        let (_, summary) = f.refresh("nvidia", true);
        let offered = summary
            .get("specs")
            .and_then(|s| s.get("nvidia")?.get("spec"));
        assert_eq!(offered, Json::parse(&official).ok().as_ref());

        // Each render node goes to its own vendor's spec, one device each.
        let mut f = Fixture::new();
        f.amd();
        f.render(1, "0x8086", "i915");
        f.render(2, "0x8086", "xe");
        f.render(3, "", "amdgpu");
        f.render(4, "0x1002", "vfio-pci");
        f.render(5, "0x1002", "amdgpu");
        f.render(6, "0x1002", "amdgpu");
        f.write("/dev/dri/renderD134", "");
        let own = |f: &Fixture, vendor| paths(&f.host.render_spec(vendor).unwrap());
        let device = |name: &str, nodes: &[&str]| {
            let nodes = nodes.iter().map(|node| format!("/dev/{node}"));
            (name.to_owned(), nodes.collect::<Vec<_>>())
        };
        let (amd0, amd1) = (
            ["dri/renderD128", "dri/card0"],
            ["dri/renderD133", "dri/card5"],
        );
        assert_eq!(
            own(&f, "amd"),
            [
                device("0", &[amd0[0], amd0[1], "kfd"]),
                device("1", &[amd1[0], amd1[1], "kfd"]),
                device("all", &[amd0[0], amd0[1], "kfd", amd1[0], amd1[1]]),
            ]
        );
        let (intel0, intel1) = (
            ["dri/renderD129", "dri/card1"],
            ["dri/renderD130", "dri/card2"],
        );
        assert_eq!(
            own(&f, "intel"),
            [
                device("0", &intel0),
                device("1", &intel1),
                device("all", &[intel0, intel1].concat()),
            ]
        );
        f.host.scope = scope(&[]);
        let node = f.host.scoped_node("/dev/kfd").unwrap();
        let info = fs::metadata("/dev/null").unwrap();
        let numbers = [info.uid(), info.gid()].map(|id| Some(Json::Int(id.into())));
        assert_eq!(["uid", "gid"].map(|key| node.get(key).cloned()), numbers);
        assert_eq!(node.get("permissions"), Some(&text("rw")));

        // Without a render node the compute node alone is no GPU, and a host without any gets no folder.
        fs::remove_dir_all(f.host.at("/dev/dri")).unwrap();
        let (code, summary) = f.refresh("all", false);
        assert_eq!((code, rows(&summary, "generated").len()), (0, 0));
        assert_eq!(summary.get("errors"), Some(&Json::Dict(vec![])));
        let Some(Json::Dict(unavailable)) = summary.get("unavailable") else {
            panic!("no list of unavailable vendors")
        };
        assert!(unavailable.iter().map(|row| row.0.as_str()).eq(VENDORS));
        assert!(!f.out("").exists());
        for vendor in ["amd", "intel"] {
            assert_eq!(f.refresh(vendor, false).0, 1, "{vendor}");
        }

        // One Intel GPU: its file and nobody else's.
        let f = Fixture::new();
        f.render(0, "0x8086", "xe");
        let (code, summary) = f.refresh("all", false);
        assert_eq!(
            (code, rows(&summary, "generated")),
            (0, &[text("intel")][..])
        );
        let names = fs::read_dir(f.out(""))
            .unwrap()
            .map(|entry| entry.unwrap().file_name());
        let names: Vec<_> = names
            .filter(|name| !name.to_string_lossy().starts_with('.'))
            .collect();
        assert_eq!(names, ["intel.json"]);

        // The driver changes between the two probes: the second read gets its own pipe.
        let f = Fixture::new();
        f.amd();
        let device = f.host.at("/sys/class/drm/renderD128/device");
        let (first, second) = (format!("{device}/vendor"), format!("{device}/second"));
        fs::remove_file(&first).unwrap();
        assert_eq!(
            run(&["mkfifo", &first, &second], None, None).unwrap().code,
            0
        );
        std::thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new().write(true).open(&first).unwrap();
            pipe.write_all(b"0x1002").unwrap();
            fs::rename(&second, &first).unwrap();
            drop(pipe);
            let mut pipe = fs::OpenOptions::new().write(true).open(&first).unwrap();
            fs::remove_file(format!("{device}/driver")).unwrap();
            pipe.write_all(b"0x1002").unwrap();
        });
        assert!(f.error("amd", "amd").contains("DRM ownership changed"));
    }

    #[test]
    fn a_bad_toolkit_answer_withdraws_the_published_spec() {
        let f = Fixture::new();
        for node in [
            "dev/mem",
            "dev/kmem",
            "dev/port",
            "sys/x/resource0",
            "proc/kcore",
        ] {
            f.link(&format!("/{node}"), "/dev/null");
        }
        let hook = format!(r#""{}""#, f.host.toolkit);
        let mounts = format!(r#""mounts":[{{"hostPath":{hook}}}]"#);
        let hooks = format!(r#""hooks":[{{"path":{hook}}}]"#);
        let nodes = r#""deviceNodes":[{"path":"/dev/nvidia0"},{"path":"/dev/nvidiactl"}]"#;
        let kind = r#""kind":"nvidia.com/gpu""#;
        let device = r#"{"name":"0"}"#;
        let edited = |old: &str, new: &str| {
            let official = f.official("");
            assert!(official.contains(old), "{old}");
            format!("cat <<'E'\n{}\nE", official.replace(old, new))
        };
        let node = |path: &str| {
            edited(
                r#"{"path":"/dev/nvidiactl"}"#,
                &format!(r#"{{"path":"/dev/nvidiactl"}},{{"path":"{path}"}}"#),
            )
        };
        let mut cases = vec![
            (
                "echo 'library mismatch' >&2; exit 42".into(),
                "failed: library mismatch",
            ),
            ("echo bad JSON".into(), "invalid CDI JSON"),
            ("echo '[]'".into(), "unexpected CDI kind"),
            (
                edited(kind, r#""kind":"intel.com/gpu""#),
                "unexpected CDI kind",
            ),
            (
                edited(r#""cdiVersion":"0.8.0","#, ""),
                "unexpected CDI kind",
            ),
            (edited(device, ""), "no NVIDIA CDI devices"),
            (edited("containerEdits", "other"), "mounts or runtime hooks"),
            (
                edited(&mounts, r#""mounts":[{"hostPath":"/nonexistent"}]"#),
                "missing driver mount",
            ),
            (
                edited(&hooks, r#""hooks":[{"path":"/nonexistent"}]"#),
                "unavailable runtime hook",
            ),
            (edited(&mounts, r#""mounts":null"#), "invalid mounts"),
            (edited(&hooks, r#""hooks":null"#), "invalid hooks"),
            (
                edited(nodes, r#""deviceNodes":null"#),
                "invalid deviceNodes",
            ),
            (
                edited(r#",{"path":"/dev/nvidiactl"}"#, ""),
                "control device",
            ),
            (
                edited(
                    &mounts,
                    &format!(r#""mounts":[{{"hostPath":{hook}}},{{"hostPath":"/proc/version"}}]"#),
                ),
                "scope violation",
            ),
        ];
        for path in [
            "/dev/mem",
            "/dev/kmem",
            "/dev/port",
            "/dev/../dev/mem",
            "/sys/x/resource0",
            "/proc/kcore",
        ] {
            cases.push((node(path), "scope violation"));
        }
        for (body, reason) in cases {
            f.nvidia("");
            assert_eq!(f.refresh("nvidia", false).0, 0);
            assert!(f.out("nvidia.yaml").exists());
            f.tool(&body);
            let (_, summary) = f.refresh("nvidia", true);
            assert_eq!(summary.get("specs"), Some(&Json::Dict(vec![])), "{body}");
            assert!(f.out("nvidia.yaml").exists(), "a dry run removed: {body}");
            let error = f.error("nvidia", "nvidia");
            assert!(error.contains(reason), "{body}: {error}");
            assert!(!f.out("nvidia.yaml").exists(), "{body}");
        }
    }

    #[test]
    fn files_of_others_are_kept() {
        let driver = "/sys/bus/pci/devices/0000:01:00.0/driver";
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();
        // The file, whether a GPU is bound, whether the ledger names it, and the outcome.
        for (name, bound, recorded, reason) in [
            ("nvidia.json", true, false, "refusing unmanaged"),
            ("nvidia.json", true, true, ""),
            ("nvidia.yaml", false, false, "refusing unmanaged"),
            ("nvidia.yaml", true, false, "refusing unmanaged"),
        ] {
            let f = Fixture::new();
            f.nvidia("");
            if !bound {
                f.link(driver, "/x/vfio-pci");
            }
            f.write(&format!("/out/{name}"), "old");
            f.write("/out/operator.yaml", "keep");
            if recorded {
                let sum = digest(&f.out(name), f.host.uid).unwrap();
                let ledger =
                    format!(r#"{{"owner":"{OWNER}","version":1,"files":{{"{name}":"{sum}"}}}}"#);
                f.write("/out/.mios-cdi-state", &ledger);
            }
            f.refresh("nvidia", true);
            assert_eq!(read(f.out(name)), "old", "a dry run changed {name}");
            if reason.is_empty() {
                assert_eq!(f.refresh("nvidia", false).0, 0);
                let published = Json::parse(&read(f.out("nvidia.yaml"))).unwrap();
                assert_eq!(Json::parse(&f.official("")).unwrap(), published);
                assert!(!f.out(name).exists());
            } else {
                let error = f.error("nvidia", "output");
                assert!(error.starts_with(reason), "{name}: {error}");
                assert_eq!(read(f.out(name)), "old");
                let other = ["nvidia.json", "nvidia.yaml"]
                    .into_iter()
                    .find(|o| *o != name);
                assert!(!f.out(other.unwrap()).exists());
            }
            assert_eq!(read(f.out("operator.yaml")), "keep");
        }

        // An edited spec outlives its GPU.
        let f = Fixture::new();
        f.nvidia("");
        assert_eq!(f.refresh("nvidia", false).0, 0);
        f.write("/out/nvidia.yaml", "edited");
        f.link(driver, "/x/vfio-pci");
        assert!(f
            .error("nvidia", "output")
            .starts_with("preserving modified"));
        assert_eq!(read(f.out("nvidia.yaml")), "edited");

        // Somebody else's ledger, and a link in place of the spec.
        let f = Fixture::new();
        f.amd();
        let ledger = r#"{"owner":"administrator","version":1,"files":{}}"#;
        f.write("/out/.mios-cdi-state", ledger);
        assert!(f
            .error("amd", "output")
            .starts_with("unrecognized CDI ownership"));
        assert!(!f.out("amd.json").exists());
        fs::remove_file(f.out(".mios-cdi-state")).unwrap();
        f.write("/operator", "keep");
        f.link("/out/amd.json", &f.host.at("/operator"));
        assert!(f.error("amd", "output").starts_with("refusing unmanaged"));
        assert_eq!(read(f.host.at("/operator").into()), "keep");
        assert!(f.out("amd.json").is_symlink());
    }

    #[test]
    fn the_scope_floor_and_the_arguments() {
        let scope = scope(&[]);
        for path in ["/dev/../dev/mem", "//dev/kmem", "/proc/kcore", "/sys"] {
            let mounts = Json::List(vec![dict([("hostPath", text(path))])]);
            let spec = dict([("containerEdits", dict([("mounts", mounts)]))]);
            assert!(scope.check(&spec).is_err(), "{path}");
        }
        for (line, expected) in [
            (
                "--vendor=amd --output-dir /x --dry-run",
                Ok(("amd".into(), "/x".into(), true)),
            ),
            ("--vendor", Err(2)),
            ("--vendor bad", Err(2)),
            ("--output-dir --json", Err(2)),
            ("x", Err(2)),
        ] {
            let args: Vec<_> = line.split_whitespace().map(String::from).collect();
            let parsed = options(&args).map(|o| (o.vendor, o.output_dir, o.dry_run));
            assert_eq!(parsed, expected, "{line}");
        }
    }
}
