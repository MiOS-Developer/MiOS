// AI-hint: The GPU-less VM that builds the MiOS-Xbox image: a throwaway overlay of the base VM plus an exchange disk, started, driven and removed through virsh, libguestfs and WinRM.
// AI-related: usr/libexec/mios/win/xbox/worker.py, usr/libexec/mios/win/xbox/build.py, tools/native/mios-install/src/xbox/capture.rs, usr/share/mios/windows/build/MiOS-Xbox-Worker.ps1
use super::{
    value::{repr, Value},
    winrm::{PowerShell, Session},
    xml::{self, Element},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use mios_runtime::support;
use std::{
    collections::BTreeSet,
    ffi::{CStr, CString},
    fmt,
    fs::{self, File, Permissions},
    io::{self, ErrorKind, Write},
    net::{Ipv4Addr, TcpStream},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{fchown, DirBuilderExt, MetadataExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

pub const TOOLS: &[mios_runtime::Tool] = &[("worker.py", main)];

const UNS: &str = "urn:schemas-microsoft-com:unattend";
const EXCHANGE_LABEL: &str = "MIOSXCHG";
/// The top directory on the exchange volume.
const EXCHANGE_ROOT: &str = "mios-build";
const GPT_BASIC_DATA: &str = "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7";
const CONNECT: &str = "qemu:///system";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3600);
/// Seconds a shutdown may take before the domain is destroyed.
const STOP_GRACE_S: u64 = 120;
/// WSMan faults raised while the shell is created, before the command runs, so a retry is safe. 0x800703FA
/// (ERROR_KEY_DELETED): the account's registry hive was unloaded between two shells; it clears once reloaded.
const TRANSIENT_WSMAN_FAULTS: &[u32] = &[0x8007_03FA];
const WINRM_RETRIES: u32 = 6;
const WINRM_RETRY: Duration = Duration::from_secs(10);

/// Never on the worker: passthrough, the shared framebuffer, the base's TPM state, SPICE and what needs it. The
/// disks and displays are replaced.
const STRIP_DEVICES: &str =
    "hostdev shmem tpm channel sound audio redirdev smartcard watchdog filesystem disk graphics";
/// What the worker sets itself or leaves to libvirt.
const STRIP_DOMAIN: &str = "uuid title metadata description currentMemory memory vcpu iothreads cputune numatune memoryBacking pm";

/// A guard or step failed: the build must stop. The base domain is untouched.
#[derive(Clone, Debug)]
pub struct WorkerError(pub String);

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WorkerError {}

impl From<io::Error> for WorkerError {
    fn from(e: io::Error) -> Self {
        WorkerError(e.to_string())
    }
}

type Result<T> = std::result::Result<T, WorkerError>;

fn fail<T>(why: impl Into<String>) -> Result<T> {
    Err(WorkerError(why.into()))
}

/// An error at `path`, which the system's own message does not name.
fn at(path: &Path) -> impl Fn(io::Error) -> WorkerError + '_ {
    move |e| WorkerError(format!("{}: {e}", path.display()))
}

fn listed(list: &str, tag: &str) -> bool {
    list.split(' ').any(|entry| entry == tag)
}

/// The end of `text`, at most `count` characters.
fn tail(text: &str, count: usize) -> &str {
    let from = text.char_indices().rev().nth(count.saturating_sub(1));
    &text[from.map_or(0, |(at, _)| at)..]
}

/// What the worker needs from this machine. Tests replace parts of it.
pub trait Host {
    /// The exit code, and stdout followed by stderr; 127 when the command cannot run or takes over an hour.
    fn run(&self, argv: &[&str]) -> (i32, String) {
        match support::run(argv, None, Some(COMMAND_TIMEOUT)) {
            Ok(done) if done.timed_out => {
                let limit = COMMAND_TIMEOUT.as_secs();
                (127, format!("{} timed out after {limit} seconds", argv[0]))
            }
            Ok(done) => {
                let both = [done.stdout, done.stderr].concat();
                (done.code, String::from_utf8_lossy(&both).into_owned())
            }
            Err(e) => (127, format!("{e}: {}", repr(argv[0]))),
        }
    }
    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }
    fn mem_available_gib(&self) -> Result<f64> {
        fs::read_to_string("/proc/meminfo")?
            .lines()
            .find_map(|line| line.strip_prefix("MemAvailable:"))
            .and_then(|rest| rest.split_whitespace().next()?.parse::<f64>().ok())
            .map(|kib| kib / (1024.0 * 1024.0))
            .ok_or_else(|| WorkerError("MemAvailable not in /proc/meminfo".into()))
    }
    /// Reads only the state in sysfs: opening /dev/watchdog* would arm it.
    fn watchdog_inactive(&self) -> Result<bool> {
        match fs::read_to_string("/sys/class/watchdog/watchdog0/state") {
            Ok(state) => Ok(state.trim() == "inactive"),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e.into()),
        }
    }
    /// Let QEMU reach the worker's files, or only check that it may be let.
    fn qemu_access(&self, cfg: &WorkerConfig, validate_only: bool) -> Result<()> {
        qemu_access(cfg, validate_only)
    }
    fn session(&self, cfg: &WorkerConfig, ip: Ipv4Addr) -> Result<Box<dyn PowerShell>> {
        let (user, password) = worker_credentials(&cfg.credential_source, &cfg.base_answer_file)?;
        let endpoint = format!("http://{ip}:{}/wsman", cfg.winrm_port);
        let (operation, read) = (cfg.op_timeout_s, cfg.read_timeout_s);
        match Session::new(&endpoint, &user, &password, &cfg.transport, operation, read) {
            Ok(session) => Ok(Box::new(session)),
            Err(e) => fail(format!("worker WinRM session refused: {e}")),
        }
    }
}

pub struct ThisHost;
impl Host for ThisHost {}

#[derive(Clone, Debug)]
pub struct WorkerConfig {
    pub name: String,
    pub base: String,
    pub target: String,
    pub memory_gib: u64,
    pub vcpus: u64,
    pub credential_source: String,
    pub base_answer_file: String,
    pub work_dir: PathBuf,
    pub exchange_gib: u64,
    pub headroom_gib: u64,
    pub boot_timeout_s: u64,
    pub build_timeout_s: u64,
    pub poll_s: u64,
    pub guestfs_mem_mib: u64,
    pub winrm_port: u16,
    pub transport: String,
    pub op_timeout_s: u64,
    pub read_timeout_s: u64,
    pub work_root: PathBuf,
}

impl WorkerConfig {
    pub fn from_spec(doc: &Value, work_dir: impl Into<PathBuf>) -> Result<Self> {
        let get = |key: &str| {
            doc.at(&format!("spec.{key}"))
                .ok_or_else(|| WorkerError(format!("the spec has no {key}")))
        };
        let text = |key: &str| match get(key)?.as_str() {
            Some(text) => Ok(text.to_owned()),
            None => fail(format!("{key} in the spec is not a string")),
        };
        let number = |key: &str| {
            let value = get(key)?.as_int().and_then(|n| u64::try_from(n).ok());
            value.ok_or_else(|| WorkerError(format!("{key} in the spec is not a whole number")))
        };
        if get("vm.worker.gpu_passthrough")?.truthy() {
            return fail("windows.xbox.vm.worker.gpu_passthrough = true is refused (the worker never holds a GPU)");
        }
        Ok(Self {
            name: text("vm.worker.name")?,
            base: text("vm.worker.overlay_of")?,
            target: text("vm.name")?,
            memory_gib: number("vm.worker.memory_gib")?,
            vcpus: number("vm.worker.vcpus")?,
            credential_source: text("vm.worker.credential_source")?,
            base_answer_file: text("vm.worker.base_answer_file")?,
            work_dir: work_dir.into(),
            exchange_gib: number("build.exchange_disk_gib")?,
            headroom_gib: number("build.memory_headroom_gib")?,
            boot_timeout_s: number("build.worker_boot_timeout_s")?,
            build_timeout_s: number("build.worker_build_timeout_s")?,
            poll_s: number("build.worker_poll_s")?,
            guestfs_mem_mib: number("build.extract_memsize_mib")?,
            winrm_port: u16::try_from(number("probe.winrm_port")?)
                .map_err(|_| WorkerError("probe.winrm_port in the spec is not a port".into()))?,
            transport: text("probe.transport")?,
            op_timeout_s: number("probe.operation_timeout_s")?,
            read_timeout_s: number("probe.read_timeout_s")?,
            work_root: absolute(Path::new(&text("build.work_root")?))?,
        })
    }
    pub fn overlay(&self) -> PathBuf {
        self.work_dir.join("worker-overlay.qcow2")
    }
    pub fn exchange(&self) -> PathBuf {
        self.work_dir.join("exchange.qcow2")
    }
    pub fn nvram(&self) -> PathBuf {
        self.work_dir.join("worker-OVMF_VARS.fd")
    }
    fn xml_path(&self) -> PathBuf {
        self.work_dir.join("worker-domain.xml")
    }
}

/// `path` from the root, with `.` and `..` resolved by name only.
fn absolute(path: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::from("/");
    for part in std::env::current_dir()?.join(path).components() {
        match part {
            Component::Normal(name) => out.push(name),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    Ok(out)
}

/// `path` without symlinks; what does not exist is kept as written.
fn realpath(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| match (path.parent(), path.file_name()) {
        (Some(up), Some(name)) => realpath(up).join(name),
        _ => path.to_owned(),
    })
}

/// Make `path` when it is missing; only the last directory is private to its owner.
fn private_dir(path: &Path) -> Result<()> {
    if let Some(up) = path.parent() {
        fs::create_dir_all(up).map_err(at(up))?;
    }
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Err(_) if path.is_dir() => Ok(()),
        done => done.map_err(at(path)),
    }
}

fn remove_if_there(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        done => done.map_err(at(path)),
    }
}

/// A file in the work directory for one command to read; it goes away when dropped.
fn written(cfg_dir: &Path, prefix: &str, text: &str) -> io::Result<tempfile::NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(cfg_dir)?;
    file.write_all(text.as_bytes())?;
    Ok(file)
}

// ---- domain XML ----

fn parse_domain(text: &str) -> Result<Element> {
    xml::parse(text.as_bytes()).map_err(|e| WorkerError(format!("domain XML: {e}")))
}

/// Refuse a worker definition that could hold a GPU or touch the base disk.
fn validate_worker_xml(root: &Element, cfg: &WorkerConfig) -> Result<()> {
    let any_type = |path: &str, kind: &str| {
        let found = root.findall(path);
        found.into_iter().any(|e| e.get("type") == Some(kind))
    };
    if root.find(".//hostdev").is_some() {
        return fail("worker XML contains a hostdev: refused (the worker never holds a GPU)");
    }
    for tag in ["shmem", "tpm"] {
        if root.find(&format!(".//devices/{tag}")).is_some() {
            return fail(format!("worker XML contains a {tag} device: refused"));
        }
    }
    if any_type(".//devices/interface", "hostdev") {
        return fail("worker XML contains a hostdev interface: refused");
    }
    if any_type(".//devices/audio", "spice") && !any_type(".//devices/graphics", "spice") {
        return fail(
            "worker XML has a SPICE audio backend without SPICE graphics (libvirt refuses it)",
        );
    }
    if let Some(topology) = root.find("./cpu/topology") {
        let sockets = topology.get("sockets").unwrap_or("1").trim().parse::<u32>();
        if !matches!(sockets, Ok(0..=2)) {
            return fail(
                "worker XML has more than 2 CPU sockets (Windows client editions use only 2)",
            );
        }
    }
    if root.findtext("name") != Some(&cfg.name) {
        return fail("worker XML name differs from windows.xbox.vm.worker.name");
    }
    let allowed = [realpath(&cfg.overlay()), realpath(&cfg.exchange())];
    for disk in root.findall(".//devices/disk") {
        let file = disk.find("source").and_then(|s| s.get("file"));
        if let Some(file) = file.filter(|file| !file.is_empty()) {
            if !allowed.contains(&realpath(Path::new(file))) {
                return fail(format!(
                    "worker XML attaches {file}: only the overlay and the exchange disk are allowed"
                ));
            }
        }
    }
    match root.findtext("./os/nvram") {
        Some(nvram) if realpath(Path::new(nvram.trim())) != realpath(&cfg.nvram()) => {
            fail("worker XML points at another domain's NVRAM")
        }
        _ => Ok(()),
    }
}

/// The file, bus and format of the base domain's first disk device.
fn base_disk(root: &Element) -> Result<(&str, &str, &str)> {
    for disk in root.findall(".//devices/disk") {
        let file = disk.find("source").and_then(|s| s.get("file"));
        if let (Some("disk"), Some(file)) = (disk.get("device"), file.filter(|f| !f.is_empty())) {
            let bus = disk
                .find("target")
                .map_or("sata", |t| t.get("bus").unwrap_or_default());
            let format = disk
                .find("driver")
                .map_or("qcow2", |d| d.get("type").unwrap_or_default());
            return Ok((file, bus, format));
        }
    }
    fail("base domain has no file-backed system disk")
}

/// The worker's definition from the base domain's inactive XML: the same firmware, machine, CPU and NIC model, which
/// the installed guest has drivers for, on the overlay and exchange disks, without any passthrough device.
fn generate_worker_xml(base: &Element, cfg: &WorkerConfig) -> Result<String> {
    if base.tag != "domain" {
        return fail("base XML is not a libvirt domain");
    }
    let bus = base_disk(base)?.1;
    let missing = |tag: &str| WorkerError(format!("base XML has no <{tag}>"));
    let mut dom = base.clone();
    dom.children.retain(|e| !listed(STRIP_DOMAIN, &e.tag));
    let name_at = dom.children.iter().position(|e| e.tag == "name");
    let name_at = name_at.ok_or_else(|| missing("name"))?;
    dom.children[name_at].text.clone_from(&cfg.name);
    let (memory, vcpus) = (cfg.memory_gib.to_string(), cfg.vcpus.to_string());
    let about = "MiOS-Xbox GPU-less DISM build worker (copy-on-write overlay; usr/libexec/mios/win/xbox/worker.py)";
    let head = [
        ("description", None, about),
        ("memory", Some(("unit", "GiB")), &memory),
        ("currentMemory", Some(("unit", "GiB")), &memory),
        ("vcpu", Some(("placement", "static")), &vcpus),
    ];
    let head = head.map(|(tag, attr, text)| {
        let mut e = Element::new(tag, attr.as_slice());
        e.text = text.into();
        e
    });
    dom.children.splice(name_at + 1..name_at + 1, head);
    if let Some(cpu) = dom.find_mut("cpu") {
        if let Some(at) = cpu.children.iter().position(|e| e.tag == "topology") {
            cpu.children.remove(at);
        }
        // Without a topology libvirt gives each vCPU its own socket, and Windows clients use only 2 sockets.
        let topology = [
            ("sockets", "1"),
            ("dies", "1"),
            ("clusters", "1"),
            ("cores", &vcpus),
            ("threads", "1"),
        ];
        cpu.children.insert(0, Element::new("topology", &topology));
    }
    // A sleeping worker would stall the build job.
    let mut pm = Element::new("pm", &[]);
    pm.sub("suspend-to-mem", &[("enabled", "no")]);
    pm.sub("suspend-to-disk", &[("enabled", "no")]);
    let features = dom.children.iter().position(|e| e.tag == "features");
    let pm_at = features.map_or(dom.children.len(), |at| at + 1);
    dom.children.insert(pm_at, pm);
    let os = dom.find_mut("os").ok_or_else(|| missing("os"))?;
    if let Some(nvram) = os.find_mut("nvram") {
        nvram.text = cfg.nvram().display().to_string();
        nvram
            .attrs
            .retain(|(key, _)| key != "template" && key != "templateFormat");
    }
    os.children.retain(|e| e.tag != "boot");
    os.sub("boot", &[("dev", "hd")]);
    let devices = dom.find_mut("devices").ok_or_else(|| missing("devices"))?;
    devices.children.retain(|e| {
        let serial = e.tag == "controller" && e.get("type") == Some("virtio-serial");
        !serial && !listed(STRIP_DEVICES, &e.tag)
    });
    for device in &mut devices.children {
        if device.tag == "interface" && device.get("type") == Some("hostdev") {
            return fail("base domain NIC is a hostdev; the worker cannot reuse it");
        }
        if device.tag == "interface" || device.tag == "video" {
            device.children.retain(|e| e.tag != "address");
        }
    }
    let prefix = if bus == "virtio" { "vd" } else { "sd" };
    for (letter, path) in [("a", cfg.overlay()), ("b", cfg.exchange())] {
        let disk = devices.sub("disk", &[("type", "file"), ("device", "disk")]);
        let driver = [("name", "qemu"), ("type", "qcow2"), ("discard", "unmap")];
        disk.sub("driver", &driver);
        disk.sub("source", &[("file", &path.display().to_string())]);
        disk.sub(
            "target",
            &[("dev", &format!("{prefix}{letter}")), ("bus", bus)],
        );
    }
    let vnc = [
        ("type", "vnc"),
        ("port", "-1"),
        ("autoport", "yes"),
        ("listen", "127.0.0.1"),
    ];
    devices.sub("graphics", &vnc);
    validate_worker_xml(&dom, cfg)?;
    dom.indent();
    Ok(dom.to_text(&[]))
}

// ---- credentials ----

/// The name and password of the first administrator in the answer file the base guest was installed from.
pub fn worker_credentials(source: &str, answer_file: &str) -> Result<(String, String)> {
    if source != "base-answer-file" {
        return fail(format!(
            "windows.xbox.vm.worker.credential_source {} unsupported",
            repr(source)
        ));
    }
    let unreadable = |why: String| {
        WorkerError(format!(
            "windows.xbox.vm.worker.base_answer_file unreadable ({why})"
        ))
    };
    let data = fs::read(answer_file).map_err(|e| unreadable(e.kind().to_string()))?;
    let root = xml::parse(&data).map_err(|_| unreadable("not well-formed XML".into()))?;
    let ns = |tag: &str| format!("{{{UNS}}}{tag}");
    for account in root.iter_tag(&ns("LocalAccount")) {
        let groups = account.findtext(&ns("Group")).unwrap_or_default();
        let admin = |group: &str| group.trim().to_lowercase() == "administrators";
        let name = account.findtext(&ns("Name")).unwrap_or_default().trim();
        let Some(password) = account.find(&ns("Password")) else {
            continue;
        };
        if name.is_empty() || !groups.split(';').any(admin) {
            continue;
        }
        let value = password.findtext(&ns("Value")).unwrap_or_default();
        let plain = password.findtext(&ns("PlainText")).unwrap_or_default();
        let value = if plain.trim().eq_ignore_ascii_case("false") {
            let decoded = decode_password(value).ok_or_else(|| {
                WorkerError("base answer file password encoding unsupported".into())
            })?;
            match decoded.strip_suffix("Password") {
                Some(bare) => bare.to_owned(),
                None => decoded,
            }
        } else {
            value.to_owned()
        };
        if !value.is_empty() {
            return Ok((name.to_owned(), value));
        }
    }
    fail("windows.xbox.vm.worker.base_answer_file has no Administrators LocalAccount with a password")
}

fn decode_password(value: &str) -> Option<String> {
    let coded = |c: &char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=');
    let packed: String = value.chars().filter(coded).collect();
    let bytes = STANDARD.decode(packed).ok()?;
    let units = bytes.chunks(2).map(|pair| match pair {
        [low, high] => Some(u16::from_le_bytes([*low, *high])),
        _ => None,
    });
    String::from_utf16(&units.collect::<Option<Vec<_>>>()?).ok()
}

// ---- guards ----

fn virsh(host: &dyn Host, args: &[&str]) -> (i32, String) {
    host.run(&[&["virsh", "-c", CONNECT], args].concat())
}

/// The domain's state, or None when libvirt does not know it.
pub fn domstate(name: &str, host: &dyn Host) -> Option<String> {
    let (code, out) = virsh(host, &["domstate", name]);
    (code == 0).then(|| out.trim().to_lowercase())
}

/// The state of a domain that is not shut off.
fn active(name: &str, host: &dyn Host) -> Option<String> {
    domstate(name, host).filter(|state| !state.is_empty() && !state.contains("shut off"))
}

/// `virsh define` must be able to read what this process writes under `work_dir`: SELinux denies it to a virsh
/// started from a confined system domain, and that would show only after the long staging step. The probe defines a
/// throwaway domain in libvirt's in-process test driver, so nothing on the host changes.
pub fn virsh_file_access(work_dir: &Path, host: &dyn Host) -> Result<()> {
    private_dir(work_dir)?;
    let text = "<domain type='test'><name>mios-virsh-probe</name><memory>1024</memory><os><type>hvm</type></os></domain>\n";
    let probe = written(work_dir, ".virsh-probe.", text)?;
    let path = probe.path().to_string_lossy();
    let (code, out) = host.run(&["virsh", "-c", "test:///default", "define", &path]);
    if code != 0 {
        return fail(format!(
            "virsh cannot read files the build writes under {} ({}): run build.py with sudo from a login shell, or \
             systemd-run it directly (a shell script under systemd-run runs as initrc_t, and SELinux confines its virsh)",
            work_dir.display(),
            tail(out.trim(), 200)
        ));
    }
    Ok(())
}

pub fn preflight(cfg: &WorkerConfig, host: &dyn Host) -> Result<()> {
    if !host.watchdog_inactive()? {
        return fail("hardware watchdog is armed: refusing to start a VM");
    }
    host.qemu_access(cfg, true)?;
    virsh_file_access(&cfg.work_dir, host)?;
    for domain in [&cfg.target, &cfg.base] {
        if let Some(state) = active(domain, host) {
            return fail(format!(
                "{domain} is {state}: the worker never runs next to the target or base VM (cold-stop it first)"
            ));
        }
    }
    if let Some(state) = active(&cfg.name, host) {
        return fail(format!("{} is already {state}", cfg.name));
    }
    let have = host.mem_available_gib()?;
    let (worker, headroom) = (cfg.memory_gib, cfg.headroom_gib);
    if have < worker as f64 + headroom as f64 {
        return fail(format!(
            "MemAvailable {have:.1} GiB < worker {worker} GiB + headroom {headroom} GiB"
        ));
    }
    Ok(())
}

// ---- QEMU's access to the work directory ----

struct Account {
    uid: u32,
    gid: u32,
    groups: Vec<u32>,
}

fn qemu_account() -> Option<Account> {
    const QEMU: &CStr = c"qemu";
    // SAFETY: each result is checked for null and read before the next lookup; getgrouplist writes at most `count`
    // ids into a buffer that long.
    unsafe {
        let uid = libc::getpwnam(QEMU.as_ptr()).as_ref()?.pw_uid;
        let gid = libc::getgrnam(QEMU.as_ptr()).as_ref()?.gr_gid;
        let mut count = 1024;
        let mut groups = vec![0; 1024];
        if libc::getgrouplist(QEMU.as_ptr(), gid, groups.as_mut_ptr(), &mut count) < 0 {
            return None;
        }
        groups.truncate(usize::try_from(count).ok()?);
        Some(Account { uid, gid, groups })
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid takes nothing and cannot fail.
    unsafe { libc::geteuid() }
}

/// Let QEMU reach the worker's files, inside the declared work root only. As a normal user there is nothing to do.
fn qemu_access(cfg: &WorkerConfig, validate_only: bool) -> Result<()> {
    if euid() != 0 {
        return Ok(());
    }
    let work = absolute(&cfg.work_dir)?;
    if cfg.work_root == Path::new("/") || !work.starts_with(&cfg.work_root) {
        return fail("worker directory escapes the configured work_root");
    }
    match qemu_account() {
        Some(qemu) => grant(&cfg.work_root, &work, &qemu, validate_only),
        None => fail("cannot resolve the host QEMU account"),
    }
}

/// Everything is opened without following links and checked before the first change.
fn grant(root: &Path, work: &Path, qemu: &Account, validate_only: bool) -> Result<()> {
    let failed = |e: io::Error| WorkerError(format!("worker access under {}: {e}", root.display()));
    let open = |up: &File, name: &std::ffi::OsStr, flags: i32| -> io::Result<File> {
        let name = CString::new(name.as_encoded_bytes())?;
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | flags;
        // SAFETY: `up` is open and `name` ends in NUL; the new descriptor belongs to the File alone.
        unsafe {
            let fd = libc::openat(up.as_raw_fd(), name.as_ptr(), flags);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(File::from_raw_fd(fd))
        }
    };
    let ancestor = |entry: &fs::Metadata, path: &Path| {
        let shift = if entry.uid() == qemu.uid {
            6
        } else if qemu.groups.contains(&entry.gid()) {
            3
        } else {
            0
        };
        if (entry.mode() >> shift) & 1 == 0 {
            let path = path.display();
            return fail(format!(
                "QEMU cannot traverse ancestor {path}; refusing to change it outside work_root"
            ));
        }
        Ok(())
    };
    let mut path = PathBuf::from("/");
    let mut current = File::open(&path).map_err(failed)?;
    ancestor(&current.metadata().map_err(failed)?, &path)?;
    let mut owners = BTreeSet::from([euid()]);
    let mut changes = Vec::new();
    for part in work.iter().skip(1) {
        path.push(part);
        let next = match open(&current, part, libc::O_DIRECTORY) {
            // Every existing ancestor passed; the rest is made only after admission.
            Err(e) if validate_only && e.kind() == ErrorKind::NotFound => return Ok(()),
            next => next.map_err(failed)?,
        };
        let entry = next.metadata().map_err(failed)?;
        current = next.try_clone().map_err(failed)?;
        if !path.starts_with(root) {
            ancestor(&entry, &path)?;
            continue;
        }
        if path == root {
            owners.insert(entry.uid());
        }
        if !owners.contains(&entry.uid()) || entry.mode() & 0o022 != 0 {
            let path = path.display();
            return fail(format!("worker directory {path} is not privately owned"));
        }
        changes.push((next, None, entry.mode() & 0o7777 | 0o010));
    }
    owners.insert(qemu.uid);
    for name in [
        "worker-overlay.qcow2",
        "exchange.qcow2",
        "worker-OVMF_VARS.fd",
    ] {
        let file = match open(&current, name.as_ref(), libc::O_NONBLOCK) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            file => file.map_err(failed)?,
        };
        let entry = file.metadata().map_err(failed)?;
        if !entry.is_file() || entry.nlink() != 1 || !owners.contains(&entry.uid()) {
            let path = work.join(name);
            return fail(format!("unsafe worker file {}", path.display()));
        }
        changes.push((file, Some(qemu.uid), 0o660));
    }
    if validate_only {
        return Ok(());
    }
    for (file, uid, mode) in changes {
        fchown(&file, uid, Some(qemu.gid)).map_err(failed)?;
        let mode = Permissions::from_mode(mode);
        file.set_permissions(mode).map_err(failed)?;
    }
    Ok(())
}

// ---- exchange disk (host side, only while the worker is off) ----

/// A thin qcow2 with one NTFS partition that holds the job tree.
pub fn prepare_exchange(cfg: &WorkerConfig, job_dir: &Path, host: &dyn Host) -> Result<()> {
    let job = job_dir.display();
    if !job_dir.is_dir() {
        return fail(format!("job directory {job} missing"));
    }
    host.qemu_access(cfg, true)?;
    private_dir(&cfg.work_dir)?;
    let exchange = cfg.exchange();
    remove_if_there(&exchange)?;
    let (path, size) = (exchange.to_string_lossy(), format!("{}G", cfg.exchange_gib));
    let (code, out) = host.run(&["qemu-img", "create", "-q", "-f", "qcow2", &path, &size]);
    if code != 0 {
        let out = tail(&out, 300);
        return fail(format!("qemu-img create exchange failed: {out}"));
    }
    let script = format!(
        "run\npart-disk /dev/sda gpt\npart-set-gpt-type /dev/sda 1 {GPT_BASIC_DATA}\n\
         mkfs ntfs /dev/sda1 label:{EXCHANGE_LABEL}\nmount /dev/sda1 /\nmkdir /{EXCHANGE_ROOT}\n\
         copy-in {job} /{EXCHANGE_ROOT}/\nmkdir /{EXCHANGE_ROOT}/out\numount-all\n"
    );
    let (code, out) = guestfish(cfg, &script, "--rw", host)?;
    if code != 0 {
        let out = tail(&out, 400);
        return fail(format!(
            "guestfish could not prepare the exchange disk: {out}"
        ));
    }
    Ok(())
}

fn guestfish(
    cfg: &WorkerConfig,
    script: &str,
    mode: &str,
    host: &dyn Host,
) -> Result<(i32, String)> {
    let script = written(&cfg.work_dir, ".guestfish-", script)?;
    Ok(host.run(&[
        "env",
        &format!("LIBGUESTFS_MEMSIZE={}", cfg.guestfs_mem_mib),
        "LIBGUESTFS_BACKEND=direct",
        "guestfish",
        mode,
        "-a",
        &cfg.exchange().to_string_lossy(),
        "-f",
        &script.path().to_string_lossy(),
    ]))
}

/// Remove the overlay once the worker is off and return the bytes freed. Done before the copy-out, so the copied
/// image never needs room next to it.
pub fn drop_overlay(cfg: &WorkerConfig, host: &dyn Host) -> Result<u64> {
    if let Some(state) = active(&cfg.name, host) {
        let name = &cfg.name;
        return fail(format!(
            "{name} is {state}: its overlay is removed only after the worker stopped"
        ));
    }
    let overlay = cfg.overlay();
    let removed =
        fs::metadata(&overlay).and_then(|st| fs::remove_file(&overlay).map(|()| st.blocks() * 512));
    match removed {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
        removed => {
            removed.map_err(|e| WorkerError(format!("cannot remove the worker overlay: {e}")))
        }
    }
}

/// Copy the job's output from the exchange disk into `dest`, read-only, and return where it is.
pub fn extract(cfg: &WorkerConfig, dest: &Path, host: &dyn Host) -> Result<PathBuf> {
    if let Some(state) = active(&cfg.name, host) {
        let name = &cfg.name;
        return fail(format!(
            "{name} is {state}: the exchange disk is read only after the worker stopped"
        ));
    }
    private_dir(dest)?;
    let script = format!(
        "run\nmount-ro /dev/sda1 /\ncopy-out /{EXCHANGE_ROOT}/out {}\numount-all\n",
        dest.display()
    );
    let (code, out) = guestfish(cfg, &script, "--ro", host)?;
    if code != 0 {
        return fail(format!("guestfish copy-out failed: {}", tail(&out, 400)));
    }
    Ok(dest.join("out"))
}

// ---- lifecycle ----

/// The base domain and its XML text are only read.
fn base_domain(cfg: &WorkerConfig, host: &dyn Host) -> Result<Element> {
    let (code, text) = virsh(host, &["dumpxml", "--inactive", &cfg.base]);
    if code != 0 {
        let (base, out) = (&cfg.base, tail(&text, 200));
        return fail(format!("cannot read the base domain {base}: {out}"));
    }
    parse_domain(&text)
}

/// Make the overlay and the NVRAM copy, and define the worker. The base's disk and NVRAM are never written.
pub fn define(cfg: &WorkerConfig, host: &dyn Host) -> Result<()> {
    host.qemu_access(cfg, true)?;
    let base = base_domain(cfg, host)?;
    let (source, _, format) = base_disk(&base)?;
    if format != "qcow2" {
        return fail(format!(
            "base disk format {}: the overlay needs a qcow2 backing file",
            repr(format)
        ));
    }
    let text = generate_worker_xml(&base, cfg)?;
    private_dir(&cfg.work_dir)?;
    let overlay = cfg.overlay();
    remove_if_there(&overlay)?;
    let overlay = overlay.to_string_lossy();
    let (code, out) = host.run(&[
        "qemu-img", "create", "-q", "-f", "qcow2", "-F", "qcow2", "-b", source, &overlay,
    ]);
    if code != 0 {
        return fail(format!("overlay creation failed: {}", tail(&out, 300)));
    }
    let nvram = base.find("./os/nvram");
    let own = nvram.map(|e| e.text.trim());
    let template = nvram.and_then(|e| e.get("template"));
    let vars = own.into_iter().chain(template).map(Path::new);
    let Some(vars) = vars.into_iter().find(|path| path.is_file()) else {
        return fail("no NVRAM source for the worker (base vars or template)");
    };
    // Not fs::copy: the copy must not take over a read-only mode.
    let nvram = cfg.nvram();
    let mut copy = File::create(&nvram).map_err(at(&nvram))?;
    io::copy(&mut File::open(vars).map_err(at(vars))?, &mut copy).map_err(at(&nvram))?;
    host.qemu_access(cfg, false)?;
    let path = cfg.xml_path();
    fs::write(&path, text).map_err(at(&path))?;
    let (code, out) = virsh(host, &["define", &path.to_string_lossy()]);
    if code != 0 {
        return fail(format!("virsh define failed: {}", tail(&out, 300)));
    }
    Ok(())
}

pub fn start(cfg: &WorkerConfig, host: &dyn Host) -> Result<()> {
    preflight(cfg, host)?;
    let (code, out) = virsh(host, &["start", &cfg.name]);
    if code != 0 {
        let (name, out) = (&cfg.name, tail(&out, 300));
        return fail(format!("virsh start {name} failed: {out}"));
    }
    Ok(())
}

/// Shut the worker down; destroy it only if it still runs after the grace time.
pub fn stop(cfg: &WorkerConfig, host: &dyn Host) {
    if active(&cfg.name, host).is_none() {
        return;
    }
    virsh(host, &["shutdown", &cfg.name]);
    for _ in 0..STOP_GRACE_S / 5 {
        host.sleep(Duration::from_secs(5));
        if active(&cfg.name, host).is_none() {
            return;
        }
    }
    virsh(host, &["destroy", &cfg.name]);
}

/// Remove the worker domain and its files; the exchange disk carried the answer file.
pub fn cleanup(cfg: &WorkerConfig, host: &dyn Host) -> Result<()> {
    stop(cfg, host);
    if domstate(&cfg.name, host).is_some() {
        virsh(host, &["undefine", &cfg.name, "--keep-nvram"]);
    }
    for path in [cfg.overlay(), cfg.exchange(), cfg.nvram(), cfg.xml_path()] {
        remove_if_there(&path)?;
    }
    Ok(())
}

fn guest_ip(cfg: &WorkerConfig, host: &dyn Host) -> Option<Ipv4Addr> {
    ["lease", "agent", "arp"].iter().find_map(|source| {
        let (code, out) = virsh(host, &["domifaddr", &cfg.name, "--source", source]);
        let words: Vec<_> = out.split_whitespace().filter(|_| code == 0).collect();
        words.windows(2).find_map(|pair| {
            let address = pair[1].split('/').next()?.parse().ok();
            address.filter(|_| pair[0].ends_with("ipv4"))
        })
    })
}

/// Run one PowerShell script and return its output. Only a transient shell-creation fault is retried.
pub fn run_ps(session: &dyn PowerShell, script: &str, host: &dyn Host) -> Result<String> {
    let mut attempt = 1;
    let reply = loop {
        let error = match session.run_ps(script) {
            Ok(reply) => break reply,
            Err(error) => error,
        };
        let code = error.wsman_fault_code;
        if attempt <= WINRM_RETRIES && code.is_some_and(|c| TRANSIENT_WSMAN_FAULTS.contains(&c)) {
            host.sleep(WINRM_RETRY);
            attempt += 1;
            continue;
        }
        let why = match code {
            Some(code) => format!("WSMan fault {code:#010x}"),
            None => format!("{:?}", error.kind),
        };
        let text: String = error.to_string().chars().take(300).collect();
        let of = WINRM_RETRIES + 1;
        return fail(format!(
            "worker WinRM call failed ({why}, attempt {attempt}/{of}): {text}"
        ));
    };
    if reply.status_code != 0 {
        let error = String::from_utf8_lossy(&reply.std_err);
        let (code, error) = (reply.status_code, tail(&error, 600));
        return fail(format!("worker command failed rc={code}: {error}"));
    }
    Ok(String::from_utf8_lossy(&reply.std_out).into_owned())
}

/// Wait until the worker answers PowerShell over WinRM.
pub fn wait_winrm(cfg: &WorkerConfig, host: &dyn Host) -> Result<Box<dyn PowerShell>> {
    let started = Instant::now();
    let mut last = "no address".to_owned();
    while started.elapsed().as_secs() < cfg.boot_timeout_s {
        if let Some(ip) = guest_ip(cfg, host) {
            let session = host.session(cfg, ip)?;
            let address = (ip, cfg.winrm_port).into();
            match TcpStream::connect_timeout(&address, Duration::from_secs(5)) {
                Err(e) => last = format!("{ip}: {}", e.kind()),
                Ok(_) => match run_ps(&*session, "$PSVersionTable.PSVersion.Major", host) {
                    Ok(_) => return Ok(session),
                    Err(e) => last = format!("{ip}: {e}"),
                },
            }
        }
        host.sleep(Duration::from_secs(cfg.poll_s));
    }
    let limit = cfg.boot_timeout_s;
    fail(format!(
        "worker WinRM not reachable within {limit}s ({last})"
    ))
}

/// `script` with $v as the exchange volume and $root as its job directory.
fn on_exchange(script: &str) -> String {
    format!(
        "$v = Get-Volume -FileSystemLabel '{EXCHANGE_LABEL}' -ErrorAction SilentlyContinue | Select-Object -First 1; \
         if (-not $v) {{ Get-Disk | Where-Object IsOffline | Set-Disk -IsOffline $false; Start-Sleep 5; \
         $v = Get-Volume -FileSystemLabel '{EXCHANGE_LABEL}' | Select-Object -First 1 }}; \
         if ($v -and -not $v.DriveLetter) {{ $v | Get-Partition | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction SilentlyContinue; \
         Start-Sleep 2; $v = Get-Volume -FileSystemLabel '{EXCHANGE_LABEL}' | Select-Object -First 1 }}; \
         if (-not $v -or -not $v.DriveLetter) {{ throw 'exchange volume {EXCHANGE_LABEL} not mounted' }}; \
         $dl = ([string]$v.DriveLetter).Trim([char]0).Trim(); \
         if (-not $dl) {{ throw 'exchange volume {EXCHANGE_LABEL} has an empty DriveLetter' }}; \
         $root = ('{{0}}:\\{EXCHANGE_ROOT}' -f $dl); {script}"
    )
}

/// Make the throwaway guest safe for a long unattended job: no Windows Update restart, no sleep, and no virus scan
/// of the exchange volume. A protected service that refuses to stop is reported, not fatal.
pub fn quiesce(session: &dyn PowerShell, host: &dyn Host) -> Result<String> {
    let script = on_exchange(
        "$ErrorActionPreference = 'Continue'; $r = @(); \
         foreach ($s in @('wuauserv','UsoSvc','WaaSMedicSvc','DoSvc')) { Stop-Service -Name $s -Force -ErrorAction SilentlyContinue; \
         Set-Service -Name $s -StartupType Disabled -ErrorAction SilentlyContinue; \
         $st = (Get-Service -Name $s -ErrorAction SilentlyContinue).Status; $r += ('{0}={1}' -f $s, $st) }; \
         $au = 'HKLM:\\SOFTWARE\\Policies\\Microsoft\\Windows\\WindowsUpdate\\AU'; New-Item -Path $au -Force | Out-Null; \
         Set-ItemProperty -Path $au -Name NoAutoUpdate -Value 1 -Type DWord; \
         Set-ItemProperty -Path $au -Name NoAutoRebootWithLoggedOnUsers -Value 1 -Type DWord; \
         foreach ($a in @('standby-timeout-ac', 'hibernate-timeout-ac', 'monitor-timeout-ac')) { & powercfg.exe /change $a 0 | Out-Null }; \
         & powercfg.exe /hibernate off | Out-Null; \
         Add-MpPreference -ExclusionPath ('{0}:\\' -f $v.DriveLetter) -ErrorAction SilentlyContinue; \
         'quiesced ' + ($r -join ' ')",
    );
    Ok(run_ps(session, &script, host)?.trim().to_owned())
}

/// Run a script of the job directory on the exchange volume; only this process's execution policy changes.
pub fn run_exchange_script(
    session: &dyn PowerShell,
    script: &str,
    args: &str,
    host: &dyn Host,
) -> Result<String> {
    let safe = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-');
    let stem = script.strip_suffix(".ps1").unwrap_or_default();
    if stem.is_empty() || !stem.chars().all(safe) {
        return fail(format!("refusing script name {}", repr(script)));
    }
    let script = on_exchange(&format!(
        "Set-ExecutionPolicy -Scope Process -ExecutionPolicy Bypass -Force; \
         & (Join-Path $root 'job\\{script}') -Root $root {args}"
    ));
    run_ps(session, &script, host)
}

fn boot_id(session: &dyn PowerShell, host: &dyn Host) -> Result<String> {
    let script =
        "(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString('o')";
    Ok(run_ps(session, script, host)?.trim().to_owned())
}

/// Restart the guest and return a session once its boot time changed.
pub fn reboot_and_wait(
    cfg: &WorkerConfig,
    session: &dyn PowerShell,
    host: &dyn Host,
) -> Result<Box<dyn PowerShell>> {
    let before = boot_id(session, host)?;
    let script = "& shutdown.exe /r /t 5 /f /d p:4:1 | Out-Null; 'rebooting'";
    run_ps(session, script, host)?;
    let started = Instant::now();
    let mut last = "not back".to_owned();
    host.sleep(Duration::from_secs(30));
    while started.elapsed().as_secs() < cfg.boot_timeout_s {
        let back = wait_winrm(cfg, host).and_then(|new| Ok((boot_id(&*new, host)?, new)));
        match back {
            Ok((id, new)) if !id.is_empty() && id != before => return Ok(new),
            Ok(_) => last = "same boot".into(),
            Err(e) => last = e.0,
        }
        host.sleep(Duration::from_secs(cfg.poll_s));
    }
    let limit = cfg.boot_timeout_s;
    fail(format!(
        "worker did not come back from the reboot within {limit}s ({last})"
    ))
}

/// Start the job as SYSTEM in a scheduled task: it outlives the WinRM shell, and DISM needs full rights.
pub fn submit_job(session: &dyn PowerShell, host: &dyn Host) -> Result<()> {
    let script = on_exchange(
        "$a = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument ('-NoProfile -ExecutionPolicy Bypass -File \"{0}\\job\\MiOS-Xbox-Worker.ps1\" -Root \"{0}\"' -f $root); \
         $p = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest; \
         $s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit (New-TimeSpan -Hours 12) -AllowStartIfOnBatteries; \
         Register-ScheduledTask -TaskPath '\\MiOS\\' -TaskName 'MiOS-Xbox-Build' -Action $a -Principal $p -Settings $s -Force | Out-Null; \
         Start-ScheduledTask -TaskPath '\\MiOS\\' -TaskName 'MiOS-Xbox-Build'",
    );
    run_ps(session, &script, host).map(drop)
}

/// Follow the job's status file until it says done or failed, logging each new stage.
pub fn poll_job(
    cfg: &WorkerConfig,
    session: &dyn PowerShell,
    host: &dyn Host,
    log: &dyn Fn(&str),
) -> Result<Value> {
    let script = on_exchange(
        "$f = Join-Path $root 'out\\status.json'; if (Test-Path $f) { Get-Content -Raw $f } else { '{}' }",
    );
    let started = Instant::now();
    let mut last = String::new();
    while started.elapsed().as_secs() < cfg.build_timeout_s {
        let text = run_ps(session, &script, host)?;
        // A half-written file is read again on the next round.
        let status = Value::parse_json(text.trim()).unwrap_or_default();
        let field = |key| status.get(key).map(Value::to_string).unwrap_or_default();
        let stage = format!("{}:{}", field("stage"), field("status"));
        if stage != last {
            log(&format!("worker {stage}"));
            last = stage;
        }
        if matches!(status["status"].text(), "done" | "failed") {
            return Ok(status);
        }
        host.sleep(Duration::from_secs(cfg.poll_s));
    }
    let limit = cfg.build_timeout_s;
    fail(format!(
        "worker job did not finish within {limit}s (last {last})"
    ))
}

// ---- command line ----

const USAGE: &str = "usage: worker.py [-h] --spec SPEC [--work-dir WORK_DIR] {xml,preflight,stop,cleanup,assert-shutoff}";
const ACTIONS: &[&str] = &["xml", "preflight", "stop", "cleanup", "assert-shutoff"];

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let (mut spec, mut work_dir, mut action) = (None, None, None);
    let usage = |why: String| {
        eprintln!("{USAGE}\nworker.py: error: {why}");
        2
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "-h" || arg == "--help" {
            println!(
                "{USAGE}\n\nMiOS-Xbox build worker manager\n\n  --spec SPEC          rendered xbox-spec.json (render_spec.py)\n  \
                 --work-dir WORK_DIR  default: <windows.xbox.build.work_root>/worker"
            );
            return 0;
        }
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let slot = match name {
            "--spec" => &mut spec,
            "--work-dir" => &mut work_dir,
            _ if action.is_none() && ACTIONS.contains(&name) => {
                action = Some(name);
                continue;
            }
            _ => return usage(format!("unrecognized argument: {arg}")),
        };
        // An option is not a value: `--work-dir --spec` must not name a directory.
        *slot = value.or_else(|| rest.next().filter(|next| !next.starts_with('-')).cloned());
        if slot.is_none() {
            return usage(format!("argument {name}: expected one argument"));
        }
    }
    let (spec, action) = match (spec, action) {
        (Some(spec), Some(action)) => (spec, action),
        (spec, action) => {
            let missing = [("--spec", spec.is_none()), ("action", action.is_none())];
            let missing: Vec<_> = missing.iter().filter(|m| m.1).map(|m| m.0).collect();
            let missing = missing.join(", ");
            return usage(format!("the following arguments are required: {missing}"));
        }
    };
    match act(&spec, work_dir.filter(|dir| !dir.is_empty()), action) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("worker: {e}");
            2
        }
    }
}

fn act(spec: &str, work_dir: Option<String>, action: &str) -> Result<()> {
    let bad = |e: &dyn fmt::Display| WorkerError(format!("{spec}: {e}"));
    let text = fs::read_to_string(spec).map_err(|e| bad(&e))?;
    let doc = Value::parse_json(&text).map_err(|e| bad(&e))?;
    let default = Path::new(doc["spec"]["build"]["work_root"].text()).join("worker");
    let cfg = WorkerConfig::from_spec(&doc, work_dir.map_or(default, PathBuf::from))?;
    let host = &ThisHost;
    match action {
        "xml" => println!("{}", generate_worker_xml(&base_domain(&cfg, host)?, &cfg)?),
        "preflight" => {
            preflight(&cfg, host)?;
            println!("worker preflight ok");
        }
        "stop" => stop(&cfg, host),
        "cleanup" => cleanup(&cfg, host)?,
        _ => {
            if let Some(state) = active(&cfg.name, host) {
                return fail(format!("{} is {state}", cfg.name));
            }
            println!("{} is shut off", cfg.name);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            testing::have,
            winrm::{Error, Kind, Reply},
        },
        *,
    };
    use std::{cell::RefCell, net::TcpListener, os::unix::fs::symlink, rc::Rc};

    const BASE: &str = r#"<domain type='kvm'>
  <name>base</name><uuid>11111111-2222-3333-4444-555555555555</uuid><memory unit='KiB'>8388608</memory><vcpu>8</vcpu>
  <os firmware='efi'><type machine='pc-q35-10.2'>hvm</type>
    <nvram template='/t.fd' templateFormat='raw' format='raw'>NVRAM</nvram><boot dev='cdrom'/></os>
  <features><acpi/></features>
  <cpu mode='host-passthrough'><topology sockets='1' cores='4' threads='2'/></cpu>
  <devices>
    <disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source file='/base/disk.qcow2'/><target dev='vda' bus='virtio'/></disk>
    <disk type='file' device='cdrom'><source file='/base/virtio.iso'/><target dev='sdc' bus='sata'/></disk>
    <channel type='spicevmc'><target type='virtio' name='com.redhat.spice.0'/></channel>
    <controller type='sata' index='0'/><controller type='virtio-serial' index='0'/>
    <interface type='network'><source network='default'/><model type='e1000e'/><address type='pci' bus='0x02'/></interface>
    <graphics type='spice'/><sound model='ich9'/><audio id='1' type='spice'/>
    <hostdev mode='subsystem' type='pci'/><shmem name='looking-glass'/><tpm model='tpm-crb'/>
  </devices>
</domain>"#;
    const WORKER: &str = r#"<domain type="kvm">
  <name>worker</name>
  <description>MiOS-Xbox GPU-less DISM build worker (copy-on-write overlay; usr/libexec/mios/win/xbox/worker.py)</description>
  <memory unit="GiB">8</memory>
  <currentMemory unit="GiB">8</currentMemory>
  <vcpu placement="static">6</vcpu>
  <os firmware="efi">
    <type machine="pc-q35-10.2">hvm</type>
    <nvram format="raw">/w/worker-OVMF_VARS.fd</nvram>
    <boot dev="hd" />
  </os>
  <features>
    <acpi />
  </features>
  <pm>
    <suspend-to-mem enabled="no" />
    <suspend-to-disk enabled="no" />
  </pm>
  <cpu mode="host-passthrough">
    <topology sockets="1" dies="1" clusters="1" cores="6" threads="1" />
  </cpu>
  <devices>
    <controller type="sata" index="0" />
    <interface type="network">
      <source network="default" />
      <model type="e1000e" />
    </interface>
    <disk type="file" device="disk">
      <driver name="qemu" type="qcow2" discard="unmap" />
      <source file="/w/worker-overlay.qcow2" />
      <target dev="vda" bus="virtio" />
    </disk>
    <disk type="file" device="disk">
      <driver name="qemu" type="qcow2" discard="unmap" />
      <source file="/w/exchange.qcow2" />
      <target dev="vdb" bus="virtio" />
    </disk>
    <graphics type="vnc" port="-1" autoport="yes" listen="127.0.0.1" />
  </devices>
</domain>"#;

    fn config(root: &Path) -> WorkerConfig {
        let root = root.display();
        let doc = format!(
            r#"{{"spec": {{"vm": {{"name": "target", "worker": {{"name": "worker", "overlay_of": "base", "memory_gib": 8,
            "gpu_passthrough": false, "vcpus": 6, "credential_source": "base-answer-file",
            "base_answer_file": "{root}/answer.xml"}}}}, "build": {{"work_root": "{root}/x/..", "memory_headroom_gib": 6,
            "exchange_disk_gib": 160, "worker_boot_timeout_s": 2, "worker_build_timeout_s": 2, "worker_poll_s": 30,
            "extract_memsize_mib": 768}}, "probe": {{"winrm_port": 1, "transport": "ntlm", "operation_timeout_s": 120,
            "read_timeout_s": 180}}}}}}"#
        );
        let doc = Value::parse_json(&doc).unwrap();
        let mut gpu = doc.clone();
        let mut node = &mut gpu;
        for key in ["spec", "vm", "worker"] {
            node = node.as_dict_mut().unwrap().get_mut(key).unwrap();
        }
        node.as_dict_mut().unwrap().insert("gpu_passthrough", true);
        assert!(WorkerConfig::from_spec(&gpu, "w").is_err());
        WorkerConfig::from_spec(&doc, format!("{root}/worker")).unwrap()
    }

    /// Answers like virsh, qemu-img, libguestfs and the guest, and records what was asked.
    struct Fake {
        base: String,
        state: RefCell<Option<&'static str>>,
        memory: f64,
        stubborn: bool,
        /// The state of the target and the base domain.
        others: [&'static str; 2],
        /// Whether virsh may not read the files written here.
        denied: bool,
        armed: bool,
        log: Rc<RefCell<Vec<String>>>,
        faults: Rc<RefCell<Vec<Error>>>,
        slept: RefCell<Vec<u64>>,
    }

    impl Fake {
        fn new(base: &str) -> Self {
            Fake {
                base: base.into(),
                state: RefCell::new(None),
                memory: 64.0,
                stubborn: false,
                others: ["shut off"; 2],
                denied: false,
                armed: false,
                log: Rc::default(),
                faults: Rc::default(),
                slept: RefCell::default(),
            }
        }
        fn guest(&self) -> Guest {
            Guest(self.log.clone(), self.faults.clone())
        }
    }

    struct Guest(Rc<RefCell<Vec<String>>>, Rc<RefCell<Vec<Error>>>);

    impl PowerShell for Guest {
        fn run_ps(&self, script: &str) -> super::super::winrm::Result<Reply> {
            if let Some(fault) = self.1.borrow_mut().pop() {
                return Err(fault);
            }
            let mut log = self.0.borrow_mut();
            let restarts = log.iter().filter(|l| l.contains("shutdown.exe")).count();
            log.push(format!("ps {script}"));
            let out = match script {
                s if s.contains("LastBootUpTime") => format!("boot-{restarts}\r\n"),
                s if s.contains("status.json") => r#"{"stage": "iso", "status": "done"}"#.into(),
                s if s.contains("-Phase bad") => {
                    return Ok(Reply {
                        status_code: 1,
                        std_err: b"capture failed".to_vec(),
                        ..Default::default()
                    })
                }
                _ => " ok \n".into(),
            };
            Ok(Reply {
                std_out: out.into_bytes(),
                ..Default::default()
            })
        }
        fn run_ps_input(&self, script: &str, _: &str) -> super::super::winrm::Result<Reply> {
            self.run_ps(script)
        }
    }

    impl Host for Fake {
        fn run(&self, argv: &[&str]) -> (i32, String) {
            let line = argv
                .join(" ")
                .replace(&format!("virsh -c {CONNECT} "), "virsh ");
            let mut state = self.state.borrow_mut();
            let out = match argv {
                [_, _, _, "domstate", "worker"] => match *state {
                    Some(state) => return (0, format!("{state}\n")),
                    None => return (1, "error: no domain".into()),
                },
                [_, _, _, "domstate", other] => {
                    let state = self.others[usize::from(*other == "base")];
                    return (0, format!("{state}\n"));
                }
                [_, _, _, "domifaddr", .., "lease"] => String::new(),
                [_, _, _, "domifaddr", ..] => " vnet0 52:54:00 ipv4 127.0.0.1/24\n".into(),
                [_, _, _, "dumpxml", ..] => self.base.clone(),
                [_, _, "test:///default", _, probe] => {
                    assert!(fs::read_to_string(probe).unwrap().contains("type='test'"));
                    assert!(probe.contains("/worker/.virsh-probe."), "{probe}");
                    if self.denied {
                        return (1, format!("error: open '{probe}': Permission denied"));
                    }
                    String::new()
                }
                [_, _, _, verb @ ("define" | "start" | "shutdown" | "destroy" | "undefine"), ..] => {
                    *state = match *verb {
                        "start" => Some("running"),
                        "undefine" => None,
                        "shutdown" if self.stubborn => Some("running"),
                        _ => Some("shut off"),
                    };
                    String::new()
                }
                ["qemu-img", .., disk, "160G"] => {
                    fs::write(disk, "x").unwrap();
                    String::new()
                }
                ["qemu-img", .., overlay] => {
                    fs::write(overlay, "overlay").unwrap();
                    String::new()
                }
                ["env", .., script] => {
                    let script = fs::read_to_string(script).unwrap();
                    self.log.borrow_mut().push(script);
                    String::new()
                }
                _ => panic!("unexpected command {line}"),
            };
            self.log.borrow_mut().push(line);
            (0, out)
        }
        fn sleep(&self, time: Duration) {
            self.slept.borrow_mut().push(time.as_secs());
        }
        fn mem_available_gib(&self) -> Result<f64> {
            Ok(self.memory)
        }
        fn watchdog_inactive(&self) -> Result<bool> {
            Ok(!self.armed)
        }
        fn qemu_access(&self, _: &WorkerConfig, _: bool) -> Result<()> {
            Ok(())
        }
        fn session(&self, _: &WorkerConfig, _: Ipv4Addr) -> Result<Box<dyn PowerShell>> {
            Ok(Box::new(self.guest()))
        }
    }

    #[test]
    fn worker_domain_keeps_the_machine_and_drops_every_shared_device() {
        let cfg = WorkerConfig {
            work_dir: "/w".into(),
            ..config(Path::new("/r"))
        };
        let text = generate_worker_xml(&parse_domain(BASE).unwrap(), &cfg).unwrap();
        assert_eq!(text, WORKER);
        if have(&["virt-xml-validate"]) {
            let xml = tempfile::NamedTempFile::new().unwrap();
            fs::write(&xml, &text).unwrap();
            let argv = ["virt-xml-validate", xml.path().to_str().unwrap(), "domain"];
            let done = mios_runtime::support::run(&argv, None, None).unwrap();
            assert_eq!(done.code, 0, "{}", String::from_utf8_lossy(&done.stderr));
        }
        let plant = |from: &str, to: &str| {
            let bad = parse_domain(&text.replacen(from, to, 1)).unwrap();
            validate_worker_xml(&bad, &cfg).unwrap_err().0
        };
        assert!(plant("<devices>", "<devices><hostdev/>").contains("hostdev"));
        assert!(plant("<devices>", "<devices><tpm/>").contains("tpm"));
        assert!(plant("<devices>", "<devices><audio type='spice'/>").contains("audio"));
        assert!(plant("/w/exchange.qcow2", "/base/disk.qcow2").contains("/base/disk.qcow2"));
        assert!(plant("/w/worker-OVMF_VARS.fd", "/base/v.fd").contains("NVRAM"));
        assert!(plant("sockets=\"1\"", "sockets=\"8\"").contains("sockets"));
    }

    #[test]
    fn one_job_runs_from_the_exchange_disk_to_the_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cfg = config(dir.path());
        cfg.winrm_port = listener.local_addr().unwrap().port();
        let vars = dir.path().join("VARS.fd");
        fs::write(&vars, "vars").unwrap();
        let host = Fake::new(&BASE.replace("NVRAM", vars.to_str().unwrap()));
        let job = dir.path().join("job");
        assert!(prepare_exchange(&cfg, &job, &host).is_err());
        fs::create_dir(&job).unwrap();
        prepare_exchange(&cfg, &job, &host).unwrap();
        define(&cfg, &host).unwrap();
        assert_eq!(fs::read(cfg.nvram()).unwrap(), b"vars");
        start(&cfg, &host).unwrap();
        let kept = drop_overlay(&cfg, &host).unwrap_err().0;
        assert!(kept.contains("only after the worker stopped") && cfg.overlay().exists());
        let guest = wait_winrm(&cfg, &host).unwrap();
        assert_eq!(quiesce(&*guest, &host).unwrap(), "ok");
        for name in ["../x.ps1", "a b.ps1", "x.cmd", "x.ps1; rm"] {
            assert!(
                run_exchange_script(&*guest, name, "", &host).is_err(),
                "{name}"
            );
        }
        let bad = run_exchange_script(&*guest, "c.ps1", "-Phase bad", &host);
        assert_eq!(
            bad.unwrap_err().0,
            "worker command failed rc=1: capture failed"
        );
        let guest = reboot_and_wait(&cfg, &*guest, &host).unwrap();
        submit_job(&*guest, &host).unwrap();
        let said = RefCell::new(Vec::new());
        let log = |line: &str| said.borrow_mut().push(line.to_owned());
        let status = poll_job(&cfg, &*guest, &host, &log).unwrap();
        assert_eq!(
            (status["stage"].text(), &said.borrow()[..]),
            ("iso", &["worker iso:done".to_owned()][..])
        );
        stop(&cfg, &host);
        assert!(drop_overlay(&cfg, &host).unwrap() > 0);
        assert_eq!(drop_overlay(&cfg, &host).unwrap(), 0);
        let out = dir.path().join("copy");
        assert_eq!(extract(&cfg, &out, &host).unwrap(), out.join("out"));
        cleanup(&cfg, &host).unwrap();
        assert_eq!(fs::read_dir(&cfg.work_dir).unwrap().count(), 0);
        let log = host.log.borrow().join("\n");
        let mut from = 0;
        for step in [
            "qemu-img create -q -f qcow2 ",
            "mkfs ntfs /dev/sda1 label:MIOSXCHG\nmount /dev/sda1 /\nmkdir /mios-build\ncopy-in ",
            "qemu-img create -q -f qcow2 -F qcow2 -b /base/disk.qcow2 ",
            "virsh define ",
            "virsh -c test:///default define ",
            "virsh start worker",
            "Register-ScheduledTask",
            "virsh shutdown worker",
            "mount-ro /dev/sda1 /\ncopy-out /mios-build/out ",
            "virsh undefine worker --keep-nvram",
        ] {
            let at = log[from..].find(step);
            from += at.unwrap_or_else(|| panic!("{step} not after {from} in {log}"));
        }
        assert!(!log.contains("destroy"));
        // The volume may have no drive letter, or a NUL for one.
        assert!(log.contains("Add-PartitionAccessPath -AssignDriveLetter"));
        assert!(log.contains(".Trim([char]0)"));
    }

    #[test]
    fn preflight_refuses_a_busy_or_full_host_and_stop_destroys_a_stuck_worker() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config(dir.path());
        let mut host = Fake::new(BASE);
        preflight(&cfg, &host).unwrap();
        let refused = |host: Fake| {
            let error = preflight(&cfg, &host).unwrap_err().0;
            // The probe file is gone, and no domain was defined or started.
            assert_eq!(fs::read_dir(&cfg.work_dir).unwrap().count(), 0);
            let asked = ["virsh define", "virsh start"];
            let log = host.log.borrow().join("\n");
            assert!(!asked.iter().any(|verb| log.contains(verb)), "{log}");
            error
        };
        let fake = || Fake::new(BASE);
        for (host, why) in [
            (
                Fake {
                    others: ["running", "shut off"],
                    ..fake()
                },
                "target is running",
            ),
            (
                Fake {
                    others: ["shut off", "paused"],
                    ..fake()
                },
                "base is paused",
            ),
            (
                Fake {
                    armed: true,
                    ..fake()
                },
                "watchdog is armed",
            ),
        ] {
            let error = refused(host);
            assert!(error.contains(why), "{error}");
        }
        let error = refused(Fake {
            denied: true,
            ..fake()
        });
        for part in ["virsh cannot read", "Permission denied", "initrc_t"] {
            assert!(error.contains(part), "{error}");
        }
        host.memory = 14.0;
        preflight(&cfg, &host).unwrap();
        for (memory, shown) in [(13.9, "13.9"), (3.0, "3.0")] {
            host.memory = memory;
            assert_eq!(
                preflight(&cfg, &host).unwrap_err().0,
                format!("MemAvailable {shown} GiB < worker 8 GiB + headroom 6 GiB")
            );
        }
        host.state = RefCell::new(Some("paused"));
        assert_eq!(
            preflight(&cfg, &host).unwrap_err().0,
            "worker is already paused"
        );
        host.stubborn = true;
        stop(&cfg, &host);
        assert_eq!(host.slept.borrow().iter().sum::<u64>(), 120);
        assert!(host.log.borrow().last().unwrap().contains("destroy"));
    }

    #[test]
    fn only_a_transient_shell_fault_is_retried() {
        let host = Fake::new(BASE);
        let fault = |code| {
            let mut fault = Error::new(Kind::WsmanFault, "refused");
            fault.wsman_fault_code = Some(code);
            fault
        };
        *host.faults.borrow_mut() = vec![fault(0x8007_03FA); 2];
        assert_eq!(run_ps(&host.guest(), "x", &host).unwrap(), " ok \n");
        assert_eq!(*host.slept.borrow(), [10, 10]);
        for (faults, why) in [
            (
                vec![fault(0x8007_03FA); 9],
                "WSMan fault 0x800703fa, attempt 7/7",
            ),
            (vec![fault(5)], "WSMan fault 0x00000005, attempt 1/7"),
            (
                vec![Error::new(Kind::ReadTimeout, "refused")],
                "ReadTimeout, attempt 1/7",
            ),
        ] {
            *host.faults.borrow_mut() = faults;
            let error = run_ps(&host.guest(), "x", &host).unwrap_err().0;
            assert_eq!(error, format!("worker WinRM call failed ({why}): refused"));
        }
    }

    #[test]
    fn credentials_come_from_the_first_administrator() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.xml");
        let file = path.to_str().unwrap();
        let read = |group: &str, value: &str, plain: &str| {
            let text = format!(
                "<unattend xmlns=\"{UNS}\"><LocalAccount><Name>u</Name><Group>{group}</Group><Password><Value>{value}</Value>\
                 <PlainText>{plain}</PlainText></Password></LocalAccount></unattend>"
            );
            fs::write(&path, text).unwrap();
            worker_credentials("base-answer-file", file)
        };
        let want = ("u".to_owned(), "pw-1".to_owned());
        assert_eq!(read("Users; Administrators", "pw-1", "true").unwrap(), want);
        let junk = "cAB3-AC0AMQA=";
        assert_eq!(read("Administrators", junk, "false").unwrap(), want);
        let hidden = "cAB3AC0AMQBQAGEAcwBzAHcAbwByAGQA";
        assert_eq!(read("Administrators", hidden, "false").unwrap(), want);
        assert!(read("Administrators", "cA=", "false")
            .unwrap_err()
            .0
            .ends_with("unsupported"));
        assert!(read("Users", "pw-1", "true").is_err());
        assert!(worker_credentials("literal", file).is_err());
        assert!(worker_credentials("base-answer-file", "/nonexistent").is_err());
    }

    #[test]
    fn qemu_is_let_into_private_directories_and_plain_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        let chmod =
            |path: &Path, mode| fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        // SAFETY: getegid takes nothing and cannot fail.
        let gid = unsafe { libc::getegid() };
        let me = Account {
            uid: euid(),
            gid,
            groups: vec![],
        };
        let other = Account {
            uid: 4242,
            gid: 4343,
            groups: vec![],
        };
        let (root, work) = (
            dir.path().join("root"),
            dir.path().join("root/build/worker"),
        );
        grant(&root, &work, &me, true).unwrap();
        assert!(!root.exists());
        fs::create_dir_all(&work).unwrap();
        let disk = work.join("exchange.qcow2");
        fs::write(&disk, "x").unwrap();
        for (path, bits) in [(&root, 0o700), (&work, 0o700), (&disk, 0o600)] {
            chmod(path, bits);
        }
        chmod(&root.join("build"), 0o700);
        grant(&root, &work, &me, true).unwrap();
        assert_eq!((mode(&work), mode(&disk)), (0o700, 0o600));
        chmod(dir.path(), 0o700);
        let refused = |account, why: &str| {
            let error = grant(&root, &work, account, false).unwrap_err().0;
            assert!(error.contains(why), "{error}");
        };
        refused(&other, "outside work_root");
        assert_eq!(mode(dir.path()), 0o700);
        let link = work.join("worker-overlay.qcow2");
        fs::hard_link(&disk, &link).unwrap();
        refused(&me, "unsafe worker file");
        fs::remove_file(&link).unwrap();
        let nvram = work.join("worker-OVMF_VARS.fd");
        for link in [&link, &nvram] {
            symlink(&disk, link).unwrap();
            refused(&me, "worker access under");
            fs::remove_file(link).unwrap();
        }
        let detour = root.join("detour");
        symlink(&work, &detour).unwrap();
        assert!(grant(&root, &detour, &me, true).is_err());
        fs::remove_file(&detour).unwrap();
        chmod(&work, 0o770);
        refused(&me, "not privately owned");
        chmod(&work, 0o700);
        assert_eq!((mode(&root), mode(&disk)), (0o700, 0o600));
        grant(&root, &work, &me, false).unwrap();
        assert_eq!(
            (mode(&root), mode(&work), mode(&disk)),
            (0o710, 0o710, 0o660)
        );
        let linked = dir.path().join("linked");
        symlink(&root, &linked).unwrap();
        assert!(grant(&linked, &linked.join("build/worker"), &me, true).is_err());
        assert_eq!(fs::read(&disk).unwrap(), b"x");

        /// This host's own access check, and no command.
        struct Strict;
        impl Host for Strict {
            fn run(&self, argv: &[&str]) -> (i32, String) {
                panic!("{argv:?}")
            }
        }
        assert!(Strict.mem_available_gib().unwrap() > 0.1);
        let mut cfg = config(dir.path());
        cfg.work_dir = format!("{}-escape/worker", cfg.work_root.display()).into();
        if euid() != 0 {
            // Past the capture of the test's output.
            let why =
                b"UNRUN the owner changes and the escape of the worker files: they need root\n";
            std::io::stderr().write_all(why).unwrap();
            return qemu_access(&cfg, false).unwrap();
        }
        assert!(define(&cfg, &Strict).unwrap_err().0.contains("escapes"));
        // The raw call changes this thread alone. An unprivileged user has nothing to grant.
        let plain = std::thread::spawn(move || {
            // SAFETY: a plain system call; -1 keeps the real and the saved id.
            let done = unsafe { libc::syscall(libc::SYS_setresuid, -1, 1000, -1) };
            (done, qemu_access(&cfg, false).is_ok())
        });
        assert_eq!(plain.join().unwrap(), (0, true));
        chmod(dir.path(), 0o755);
        for name in ["worker-overlay.qcow2", "worker-OVMF_VARS.fd"] {
            fs::write(work.join(name), "x").unwrap();
        }
        chmod(&disk, 0o600);
        grant(&root, &work, &other, false).unwrap();
        let owner = |path: &Path| {
            let entry = fs::metadata(path).unwrap();
            (entry.uid(), entry.gid(), entry.mode() & 0o777)
        };
        for path in [&root, &root.join("build"), &work] {
            assert_eq!(owner(path), (0, 4343, 0o710));
        }
        for path in [&disk, &link, &nvram] {
            assert_eq!(owner(path), (4242, 4343, 0o660));
        }
        assert_eq!(mode(dir.path()), 0o755);
    }
}
