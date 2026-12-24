// AI-hint: Measures each boot trust boundary of a host (Secure Boot, UKI, composefs mode, commit signature, fs-verity digests); `report --enforce` exits 1 only when a required boundary was measured and does not hold.
// AI-doc: usr/share/doc/mios/manual/ch71-composefs-sealing.md
// AI-related: usr/libexec/mios/mios-boot-chain-verify, usr/lib/greenboot/check/required.d/52-mios-composefs.sh, usr/share/mios/mios.toml
use crate::support::{Json, Outcome};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::OsString,
    fmt::Write as _,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom, Write as _},
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

pub const TOOLS: &[crate::Tool] = &[("mios-boot-chain-verify", main)];

const BOUNDARIES: [&str; 5] = [
    "secure_boot",
    "uki",
    "composefs",
    "commit_signature",
    "fsverity",
];
const EFI_GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
const EFI_LOADER: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
const EFI_SHIM: &str = "605dab50-e046-4300-abb6-3dd810dd8b23";
const VERITY_BLOCK: usize = 4096;
/// _IOWR('f', 134, struct fsverity_digest)
const FS_IOC_MEASURE_VERITY: u32 = 0xC004_6686;
const FS_VERITY_HASH_ALG_SHA256: u8 = 1;
const DEFAULT_OBJECT_SAMPLE: i64 = 64;
/// The keys ostree-prepare-root may record that a boundary or the report reads.
const BOOTED_KEYS: [&str; 5] = [
    "composefs",
    "composefs.signed",
    "composefs.verity",
    "root.transient",
    "sysroot.ro",
];

fn little_endian(bytes: &[u8]) -> u64 {
    let digits = bytes.iter().rev();
    digits.fold(0, |sum, byte| sum << 8 | u64::from(*byte))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The OS error text without Rust's " (os error N)".
fn strerror(error: &std::io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_owned()
}

// ---- fs-verity ----

/// The fs-verity sha256 digest of a file, recomputed in userspace (4096-byte blocks, no salt).
/// What the digest WOULD be, not evidence of kernel enforcement.
fn userspace_digest(path: &Path) -> std::io::Result<String> {
    let hash_blocks = |mut input: &mut dyn Read| -> std::io::Result<(u64, Vec<u8>)> {
        let (mut size, mut hashes) = (0, Vec::new());
        let mut block = Vec::with_capacity(VERITY_BLOCK);
        loop {
            block.clear();
            let read = (&mut input)
                .take(VERITY_BLOCK as u64)
                .read_to_end(&mut block)?;
            if read == 0 {
                return Ok((size, hashes));
            }
            size += read as u64;
            block.resize(VERITY_BLOCK, 0);
            hashes.extend_from_slice(&Sha256::digest(&block));
        }
    };
    let mut file = BufReader::with_capacity(1 << 20, File::open(path)?);
    let (size, mut root) = hash_blocks(&mut file)?;
    while root.len() > 32 {
        root = hash_blocks(&mut root.as_slice())?.1;
    }
    let mut descriptor = [0u8; 256];
    descriptor[..3].copy_from_slice(&[1, FS_VERITY_HASH_ALG_SHA256, 12]);
    descriptor[8..16].copy_from_slice(&size.to_le_bytes());
    descriptor[16..16 + root.len()].copy_from_slice(&root);
    Ok(hex(&Sha256::digest(descriptor)))
}

/// The digest the kernel holds for the file. Without one the reason is "not-enabled" (the file has
/// no fs-verity state), "unsupported" (the filesystem has no fs-verity) or the OS error.
fn kernel_digest(path: &Path) -> Result<String, String> {
    let file = File::open(path).map_err(|error| format!("open: {}", strerror(&error)))?;
    let mut buf = [0u8; 68];
    buf[2..4].copy_from_slice(&64u16.to_le_bytes());
    // SAFETY: buf is a struct fsverity_digest header plus the 64 digest bytes the header announces.
    let rc = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            FS_IOC_MEASURE_VERITY as _,
            buf.as_mut_ptr(),
        )
    };
    if rc < 0 {
        let error = std::io::Error::last_os_error();
        return Err(match error.raw_os_error() {
            Some(libc::ENODATA) => "not-enabled".into(),
            Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL) => "unsupported".into(),
            _ => format!("ioctl: {}", strerror(&error)),
        });
    }
    let algorithm = little_endian(&buf[..2]);
    if algorithm != u64::from(FS_VERITY_HASH_ALG_SHA256) {
        return Err(format!("unexpected hash algorithm {algorithm}"));
    }
    let size = little_endian(&buf[2..4]).min(64) as usize;
    Ok(hex(&buf[4..4 + size]))
}

/// How files are measured and where helper commands are looked up.
struct Probe {
    kernel: fn(&Path) -> Result<String, String>,
    userspace: bool,
    path: OsString,
}

impl Probe {
    fn new(userspace: bool) -> Self {
        Self {
            kernel: kernel_digest,
            userspace,
            path: std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into()),
        }
    }

    /// (digest, method): the kernel first; the userspace recompute only on request, and named as such.
    fn measure(&self, path: &Path) -> (Option<String>, String) {
        match (self.kernel)(path) {
            Ok(digest) => (Some(digest), "kernel-ioctl".into()),
            Err(reason) if self.userspace => match userspace_digest(path) {
                Ok(digest) => (
                    Some(digest),
                    format!("userspace-recompute (kernel: {reason})"),
                ),
                Err(error) => (None, format!("read: {}", strerror(&error))),
            },
            Err(reason) => (None, reason),
        }
    }

    fn which(&self, name: &str) -> Option<PathBuf> {
        // An empty PATH holds no commands; split_paths would read it as the working directory.
        std::env::split_paths(&self.path)
            .filter(|_| !self.path.is_empty())
            .map(|dir| dir.join(name))
            .find(|path| {
                path.metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
    }
}

fn run(tool: &Path, args: &[&str]) -> Outcome<Output> {
    Command::new(tool)
        .args(args)
        .output()
        .map_err(|error| format!("{}: {error}", tool.display()).into())
}

// ---- Host inputs, every path resolved under --root ----

/// Lexical `os.path.normpath` of an absolute path.
fn normalize(path: &str) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

struct Host {
    root: String,
}

impl Host {
    fn new(root: &str) -> Outcome<Self> {
        let cwd = std::env::current_dir()?;
        Ok(Self {
            root: normalize(&cwd.join(root).to_string_lossy()),
        })
    }

    fn path(&self, rel: &str) -> String {
        format!(
            "{}/{}",
            self.root.trim_end_matches('/'),
            rel.trim_start_matches('/')
        )
    }

    fn exists(&self, rel: &str) -> bool {
        Path::new(&self.path(rel)).exists()
    }

    fn bytes(&self, rel: &str) -> Option<Vec<u8>> {
        std::fs::read(self.path(rel)).ok()
    }

    fn read(&self, rel: &str) -> Option<String> {
        self.bytes(rel)
            .map(|data| String::from_utf8_lossy(&data).into_owned())
    }

    fn trimmed(&self, rel: &str) -> String {
        self.read(rel).unwrap_or_default().trim().to_owned()
    }

    /// The variable's data, without the 4 attribute bytes efivarfs prepends.
    fn efivar(&self, name: &str, guid: &str) -> Option<Vec<u8>> {
        let data = self.bytes(&format!("/sys/firmware/efi/efivars/{name}-{guid}"))?;
        data.get(4..).map(<[u8]>::to_vec)
    }

    fn efi_string(&self, name: &str) -> Option<String> {
        let units: Vec<u16> = self
            .efivar(name, EFI_LOADER)?
            .chunks(2)
            .map(|pair| match pair {
                [low, high] => u16::from_le_bytes([*low, *high]),
                _ => 0xFFFD,
            })
            .collect();
        Some(
            String::from_utf16_lossy(&units)
                .trim_end_matches('\0')
                .to_owned(),
        )
    }

    fn has_efi(&self) -> bool {
        Path::new(&self.path("/sys/firmware/efi")).is_dir()
    }

    fn cmdline(&self) -> String {
        self.trimmed("/proc/cmdline")
    }

    fn karg(&self, key: &str) -> Option<String> {
        self.cmdline()
            .split_whitespace()
            .find_map(|token| match token.strip_prefix(key)? {
                "" => Some(String::new()),
                rest => rest.strip_prefix('=').map(str::to_owned),
            })
    }

    /// The visible root mount: the last "/" entry of mountinfo.
    fn root_mount(&self) -> Option<Value> {
        let text = self.read("/proc/self/mountinfo")?;
        text.lines().rev().find_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let left: Vec<_> = left.split_whitespace().collect();
            let right: Vec<_> = right.split_whitespace().collect();
            (left.len() >= 6 && right.len() >= 2 && left[4] == "/").then(|| {
                json!({"fstype": right[0], "source": right[1], "mount_opts": left[5],
                       "super_opts": right.get(2).unwrap_or(&"")})
            })
        })
    }

    fn substrate(&self) -> &'static str {
        let release = self.trimmed("/proc/sys/kernel/osrelease").to_lowercase();
        if self.exists("/run/ostree-booted") {
            "bootc-ostree"
        } else if release.contains("microsoft")
            || self.exists("/proc/sys/fs/binfmt_misc/WSLInterop")
        {
            "wsl"
        } else if self.exists("/run/.containerenv") || self.exists("/.dockerenv") {
            "container"
        } else {
            "package-mode"
        }
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
    }
}

/// A value as the text report prints it.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

struct Policy {
    require: Vec<String>,
    strict: Value,
    uki_cert: Value,
    object_sample: Value,
    source: &'static str,
}

/// [security.boot_chain] from the vendor and host layers. The user layer is not read: which
/// boundaries a boot must hold is a system decision.
fn load_policy(host: &Host) -> Outcome<Policy> {
    let mut policy = Policy {
        require: vec!["composefs".into(), "fsverity".into()],
        strict: json!(false),
        uki_cert: json!(""),
        object_sample: json!(DEFAULT_OBJECT_SAMPLE),
        source: "defaults",
    };
    let mut unusable = None;
    for rel in ["/usr/share/mios/mios.toml", "/etc/mios/mios.toml"] {
        let Some(data) = host.bytes(rel) else {
            continue;
        };
        let text = String::from_utf8(data).map_err(|error| format!("{rel}: {error}"))?;
        // A file that does not parse is skipped; one with a byte order mark counts as such.
        if text.starts_with('\u{feff}') {
            continue;
        }
        let Ok(data) = text.parse::<toml::Table>() else {
            continue;
        };
        let section = match data.get("security") {
            None => continue,
            Some(toml::Value::Table(security)) => security.get("boot_chain"),
            // An empty value is no section, so the defaults keep applying.
            Some(value) if !truthy(&serde_json::to_value(value)?) => continue,
            Some(_) => return Err(format!("{rel}: security is not a table").into()),
        };
        let Some(toml::Value::Table(section)) = section else {
            continue;
        };
        let set = |key: &str| -> Outcome<Option<Value>> {
            let value = section.get(key).map(serde_json::to_value).transpose()?;
            Ok(value.filter(|value| value != ""))
        };
        let require = set("require")?;
        if require.is_some() {
            unusable = None;
        }
        match require {
            None => {}
            Some(Value::Array(names)) => policy.require = names.iter().map(shown).collect(),
            // A bare string is not a list: its letters are unknown boundaries, so the boot fails.
            Some(Value::String(name)) => policy.require = name.chars().map(String::from).collect(),
            // The keys of a table are the names it requires.
            Some(Value::Object(names)) if !section["require"].is_datetime() => {
                policy.require = names.into_iter().map(|(name, _)| name).collect();
            }
            // Only an error when no higher layer replaces it.
            Some(_) => unusable = Some(format!("{rel}: boot_chain.require is not a list")),
        }
        for (key, slot) in [
            ("strict", &mut policy.strict),
            ("uki_cert", &mut policy.uki_cert),
            ("object_sample", &mut policy.object_sample),
        ] {
            if let Some(value) = set(key)? {
                *slot = value;
            }
        }
        policy.source = rel;
    }
    match unusable {
        Some(why) => Err(why.into()),
        None => Ok(policy),
    }
}

/// `section` of an INI text as configparser reads it: a line indented deeper than its option
/// continues the value, a repeated option wins, [DEFAULT] fills gaps, any junk line is an error.
fn ini_section(text: &str, section: &str) -> Result<HashMap<String, String>, String> {
    let mut sections: HashMap<String, HashMap<String, String>> = HashMap::new();
    let (mut current, mut option, mut indent) = (None::<String>, None::<String>, 0);
    let mut junk = None;
    for (index, line) in text.split('\n').enumerate() {
        let value = line.trim();
        if value.is_empty() || value.starts_with(['#', ';']) {
            continue;
        }
        let depth = line.chars().take_while(|c| c.is_whitespace()).count();
        if let (Some(name), Some(key)) = (&current, &option) {
            if depth > indent {
                if let Some(held) = sections.get_mut(name).and_then(|rows| rows.get_mut(key)) {
                    held.push('\n');
                    held.push_str(value);
                }
                continue;
            }
        }
        indent = depth;
        let header = value
            .strip_prefix('[')
            .and_then(|rest| rest.rfind(']').map(|end| &rest[..end]));
        if let Some(name) = header.filter(|name| !name.is_empty()) {
            sections.entry(name.to_owned()).or_default();
            (current, option) = (Some(name.to_owned()), None);
            continue;
        }
        let Some(rows) = current.as_ref().and_then(|name| sections.get_mut(name)) else {
            return Err(format!("line {} is outside any section", index + 1));
        };
        match value.split_once(['=', ':']) {
            Some((key, set)) if !key.trim().is_empty() => {
                let key = key.trim().to_lowercase();
                rows.insert(key.clone(), set.trim().to_owned());
                option = Some(key);
            }
            _ => {
                junk.get_or_insert(index + 1);
            }
        }
    }
    if let Some(line) = junk {
        return Err(format!("line {line} is not a section or an option"));
    }
    let Some(own) = sections.remove(section) else {
        return Ok(HashMap::new());
    };
    let mut rows = sections.remove("DEFAULT").unwrap_or_default();
    rows.extend(own);
    Ok(rows)
}

struct PrepareRoot {
    path: Option<&'static str>,
    mode: String,
    keypath: String,
    error: String,
}

/// The effective [composefs] settings: /etc/ostree overrides /usr/lib/ostree.
fn prepare_root_conf(host: &Host) -> PrepareRoot {
    let mut conf = PrepareRoot {
        path: None,
        mode: "unset".into(),
        keypath: String::new(),
        error: String::new(),
    };
    for rel in [
        "/etc/ostree/prepare-root.conf",
        "/usr/lib/ostree/prepare-root.conf",
    ] {
        let Some(text) = host.read(rel) else {
            continue;
        };
        conf.path = Some(rel);
        match ini_section(&text, "composefs") {
            Err(error) => (conf.mode, conf.error) = ("unparseable".into(), error),
            Ok(rows) => {
                let get = |key: &str| {
                    rows.get(key)
                        .map(|value| value.trim().trim_matches('"').to_owned())
                        .unwrap_or_default()
                };
                conf.keypath = get("keypath");
                let raw = get("enabled").to_lowercase();
                conf.mode = match raw.as_str() {
                    "true" | "1" => "yes".into(),
                    "false" | "no" | "0" => "off".into(),
                    "" => "unset".into(),
                    _ => raw,
                };
            }
        }
        break;
    }
    conf
}

/// The keys of a serialized GVariant a{sv}; None when the framing does not hold.
fn vardict_keys(data: &[u8]) -> Option<BTreeSet<String>> {
    // (value of the framing offset ending at `end`, its width) in a container of `data`'s size.
    fn offset(data: &[u8], index_from_end: usize) -> Option<(usize, usize)> {
        let width: usize = match data.len() {
            0..=0xff => 1,
            0x100..=0xffff => 2,
            0x1_0000..=0xffff_ffff => 4,
            _ => 8,
        };
        let end = data.len().checked_sub(width.checked_mul(index_from_end)?)?;
        let bytes = data.get(end.checked_sub(width)?..end)?;
        Some((usize::try_from(little_endian(bytes)).ok()?, width))
    }
    let mut keys = BTreeSet::new();
    if data.is_empty() {
        return Some(keys);
    }
    let (table, width) = offset(data, 0)?;
    let count = data.len().checked_sub(table)? / width;
    let mut start = 0usize;
    for index in 0..count {
        let end = offset(data, count - 1 - index)?.0;
        let entry = data.get(start.next_multiple_of(8)..end)?;
        let key = entry.get(..offset(entry, 0)?.0)?.strip_suffix(b"\0")?;
        keys.insert(std::str::from_utf8(key).ok()?.to_owned());
        start = end;
    }
    Some(keys)
}

/// Keys ostree-prepare-root recorded in /run/ostree-booted.
fn booted_keys(host: &Host) -> BTreeSet<String> {
    let Some(data) = host.bytes("/run/ostree-booted") else {
        return BTreeSet::new();
    };
    vardict_keys(&data)
        .filter(|keys| !keys.is_empty())
        .unwrap_or_else(|| {
            let holds = |key: &str| {
                let needle = [key.as_bytes(), b"\0"].concat();
                data.windows(needle.len()).any(|window| window == needle)
            };
            BOOTED_KEYS
                .into_iter()
                .filter(|key| holds(key))
                .map(str::to_owned)
                .collect()
        })
}

// ---- PE / UKI ----

/// {section name: (file offset, size)} of a PE image; empty when it is not one.
fn pe_sections(path: &str) -> HashMap<String, (u64, u64)> {
    let parse = || -> std::io::Result<HashMap<String, (u64, u64)>> {
        let mut out = HashMap::new();
        let mut file = File::open(path)?;
        let mut read = |offset: u64, size: u64| -> std::io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            file.seek(SeekFrom::Start(offset))?;
            (&mut file).take(size).read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        let u32_at = |bytes: &[u8], at: usize| little_endian(&bytes[at..at + 4]);
        let head = read(0, 0x40)?;
        if head.len() < 0x40 || !head.starts_with(b"MZ") {
            return Ok(out);
        }
        let pe = u32_at(&head, 0x3c);
        let coff = read(pe, 24)?;
        if coff.len() < 24 || !coff.starts_with(b"PE\0\0") {
            return Ok(out);
        }
        let count = little_endian(&coff[6..8]);
        let optional = little_endian(&coff[20..22]);
        let table = read(pe + 24 + optional, 40 * count)?;
        for entry in table.chunks(40).filter(|entry| entry.len() == 40) {
            let name = String::from_utf8_lossy(&entry[..8]);
            let (vsize, rsize) = (u32_at(entry, 8), u32_at(entry, 16));
            let size = if vsize == 0 { rsize } else { vsize.min(rsize) };
            out.insert(
                name.trim_end_matches('\0').to_owned(),
                (u32_at(entry, 20), size),
            );
        }
        Ok(out)
    };
    parse().unwrap_or_default()
}

fn norm_cmdline(text: &str) -> String {
    let text = text.replace('\0', " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct UkiResult {
    /// (check, status, detail) in the order the checks ran.
    checks: Vec<(&'static str, &'static str, String)>,
    baked_cmdline: Option<String>,
}

impl UkiResult {
    fn failed(&self) -> Vec<&'static str> {
        let failed = self.checks.iter().filter(|check| check.1 == "fail");
        failed.map(|check| check.0).collect()
    }

    fn status(&self) -> &'static str {
        if !self.failed().is_empty() {
            "fail"
        } else if self.checks.iter().any(|check| check.1 == "unmeasurable") {
            "unmeasurable"
        } else {
            "pass"
        }
    }

    fn checks_json(&self) -> Value {
        let rows = self.checks.iter().map(|(name, status, detail)| {
            (
                (*name).to_owned(),
                json!({"status": status, "detail": detail}),
            )
        });
        Value::Object(rows.collect())
    }
}

/// Check one UKI file. Each sub-boundary is reported on its own so a wrong key is told apart from a
/// wrong command line or a file that is not a UKI.
fn verify_uki(
    probe: &Probe,
    path: &str,
    cert: Option<&str>,
    expect: Option<&str>,
) -> Outcome<UkiResult> {
    let mut res = UkiResult {
        checks: Vec::new(),
        baked_cmdline: None,
    };
    let is_file = Path::new(path).is_file();
    let sections = if is_file {
        pe_sections(path)
    } else {
        HashMap::new()
    };
    if sections.is_empty() {
        let why = ["no such file", "not a PE image"][usize::from(is_file)];
        res.checks.push(("uki-structure", "fail", why.into()));
        return Ok(res);
    }
    let missing: Vec<_> = [".linux", ".initrd", ".cmdline"]
        .into_iter()
        .filter(|name| !sections.contains_key(*name))
        .collect();
    res.checks.push(if missing.is_empty() {
        let detail = "kernel, initramfs and command line are embedded";
        ("uki-structure", "pass", detail.into())
    } else {
        let detail = format!("missing section(s): {}", missing.join(", "));
        ("uki-structure", "fail", detail)
    });

    if let Some((offset, size)) = sections.get(".cmdline") {
        let mut file = File::open(path)?;
        let mut data = Vec::new();
        file.seek(SeekFrom::Start(*offset))?;
        file.take(*size).read_to_end(&mut data)?;
        let baked = norm_cmdline(&String::from_utf8_lossy(&data));
        if let Some(expect) = expect {
            let (status, verb) = if baked == norm_cmdline(expect) {
                ("pass", "matches")
            } else {
                ("fail", "differs from")
            };
            let detail = format!("baked command line {verb} the expected one");
            res.checks.push(("uki-cmdline", status, detail));
        }
        res.baked_cmdline = Some(baked);
    }

    let (status, detail) = match cert.filter(|cert| !cert.is_empty()) {
        None => (
            "inactive",
            "no certificate given; the signature was not checked".into(),
        ),
        Some(cert) => match probe.which("sbverify") {
            None => ("unmeasurable", "sbverify not found".into()),
            Some(_) if !Path::new(cert).is_file() => {
                ("fail", format!("certificate {cert} not found"))
            }
            Some(tool) => {
                let done = run(&tool, &["--cert", cert, path])?;
                if done.status.success() {
                    (
                        "pass",
                        format!("sbverify accepted the signature against {cert}"),
                    )
                } else {
                    let text = [done.stdout, done.stderr].concat();
                    let text = String::from_utf8_lossy(&text);
                    let tail = text.trim().lines().last().unwrap_or_default();
                    (
                        "fail",
                        format!("sbverify rejected it against {cert}: {tail}"),
                    )
                }
            }
        },
    };
    res.checks.push(("uki-signature", status, detail));
    Ok(res)
}

// ---- composefs backing objects ----

/// Measure up to `sample` (0 = all) of the files a composefs image stores outside itself against the
/// digests `composefs-info dump` says the image records.
fn verify_objects(probe: &Probe, image: &str, basedir: &str, sample: i64) -> Outcome<Value> {
    let mut res = json!({"image": image, "basedir": basedir, "boundary": "backing-objects",
                         "checked": 0, "kernel_measured": 0, "bad": [], "status": "pass"});
    let dump = match probe.which("composefs-info") {
        None => Err("composefs-info not found".to_owned()),
        Some(tool) => {
            let done = run(&tool, &["dump", image])?;
            if done.status.success() {
                Ok(done.stdout)
            } else {
                let why = String::from_utf8_lossy(&done.stderr);
                Err(format!("composefs-info dump failed: {}", why.trim()))
            }
        }
    };
    let dump = match dump {
        Ok(dump) => String::from_utf8_lossy(&dump).into_owned(),
        Err(why) => {
            res["status"] = json!("unmeasurable");
            res["detail"] = json!(why);
            return Ok(res);
        }
    };
    let (mut checked, mut kernel_measured, mut unmeasured) = (0i64, 0i64, 0i64);
    let (mut bad, mut unmeasured_reason) = (Vec::new(), None);
    let mut seen = HashSet::new();
    for line in dump.lines() {
        let f: Vec<_> = line.split(' ').collect();
        if f.len() < 11 || f[8] == "-" || f[10] == "-" || !f[2].starts_with("10") {
            continue;
        }
        let (path, object, want) = (f[0], f[8], f[10]);
        if !seen.insert(object) || (sample != 0 && checked + unmeasured >= sample) {
            continue;
        }
        let target = Path::new(basedir).join(object);
        if !target.is_file() {
            bad.push(json!({"path": path, "object": object, "reason": "missing"}));
            checked += 1;
            continue;
        }
        match probe.measure(&target) {
            (Some(got), method) => {
                checked += 1;
                kernel_measured += i64::from(method == "kernel-ioctl");
                if got != want.to_lowercase() {
                    bad.push(
                        json!({"path": path, "object": object, "reason": "digest mismatch",
                                    "expected": want, "measured": got}),
                    );
                }
            }
            (None, method) if method == "not-enabled" => {
                bad.push(
                    json!({"path": path, "object": object, "reason": "fs-verity not enabled"}),
                );
                checked += 1;
            }
            (None, method) => {
                unmeasured += 1;
                unmeasured_reason.get_or_insert(method);
            }
        }
    }
    let by_kernel = !probe.userspace || (checked > 0 && kernel_measured == checked);
    let method = if by_kernel {
        "kernel-ioctl"
    } else {
        "userspace-recompute"
    };
    let (status, detail) = if !bad.is_empty() {
        let detail = format!(
            "{} of {checked} backing object(s) do not match the image",
            bad.len()
        );
        ("fail", detail)
    } else if checked == 0 {
        let why = unmeasured_reason
            .as_deref()
            .unwrap_or("the image stores none");
        let detail = format!("no backing object could be measured ({why})");
        ("unmeasurable", detail)
    } else {
        let detail =
            format!("{checked} backing object(s) match the digests the image records ({method})");
        ("pass", detail)
    };
    for (key, value) in [
        ("checked", json!(checked)),
        ("kernel_measured", json!(kernel_measured)),
        ("bad", json!(bad)),
        ("objects_total", json!(seen.len())),
        ("unmeasured", json!(unmeasured)),
        ("method", json!(method)),
        ("status", json!(status)),
        ("detail", json!(detail)),
    ] {
        res[key] = value;
    }
    if let Some(reason) = unmeasured_reason {
        res["unmeasured_reason"] = json!(reason);
    }
    Ok(res)
}

// ---- Boundaries ----

/// (status, detail); the evidence is filled in through `ev`.
type Boundary = Outcome<(&'static str, String)>;

fn or_null(text: &str) -> Value {
    if text.is_empty() {
        Value::Null
    } else {
        json!(text)
    }
}

fn check_secure_boot(host: &Host, ev: &mut Value) -> Boundary {
    if !host.has_efi() {
        return Ok((
            "unmeasurable",
            "no EFI variables: not UEFI-booted, or efivarfs is not mounted".into(),
        ));
    }
    let first = |name| {
        host.efivar(name, EFI_GLOBAL)
            .map(|data| hex(&data[..data.len().min(1)]))
    };
    let (secure, setup) = (first("SecureBoot"), first("SetupMode"));
    *ev = json!({"SecureBoot": secure, "SetupMode": setup,
                    "kernel_lockdown": or_null(&host.trimmed("/sys/kernel/security/lockdown"))});
    let (status, detail) = match (secure.as_deref(), setup.as_deref()) {
        (None, _) => ("unmeasurable", "the SecureBoot variable is not readable"),
        (Some("01"), None | Some("00")) => (
            "pass",
            "firmware reports Secure Boot enabled, in user mode",
        ),
        (Some("01"), _) => (
            "fail",
            "Secure Boot is on but firmware is in setup mode: keys can be replaced without authentication",
        ),
        _ => ("fail", "firmware reports Secure Boot disabled"),
    };
    Ok((status, detail.into()))
}

fn find_booted_uki(host: &Host, ident: &str) -> Option<String> {
    if ident.is_empty() {
        return None;
    }
    let rel = ident.replace('\\', "/");
    let rel = rel.trim_start_matches('/');
    "/boot/efi /efi /boot /sysroot/boot/efi /sysroot/boot"
        .split(' ')
        .find_map(|esp| {
            let base = PathBuf::from(host.path(esp));
            // FAT is case-insensitive; the variable keeps the firmware's spelling.
            let folded = || {
                rel.split('/').try_fold(base.clone(), |dir, part| {
                    let part = part.to_lowercase();
                    std::fs::read_dir(dir)
                        .ok()?
                        .flatten()
                        .find(|entry| entry.file_name().to_string_lossy().to_lowercase() == part)
                        .map(|entry| entry.path())
                })
            };
            Some(base.join(rel))
                .filter(|path| path.is_file())
                .or_else(|| folded().filter(|path| path.is_file()))
        })
        .map(|path| path.to_string_lossy().into_owned())
}

fn check_uki(host: &Host, policy: &Policy, probe: &Probe, ev: &mut Value) -> Boundary {
    if !host.has_efi() {
        return Ok((
            "unmeasurable",
            "no EFI variables: cannot tell how the kernel was started".into(),
        ));
    }
    let (stub, ident) = (
        host.efi_string("StubInfo"),
        host.efi_string("StubImageIdentifier"),
    );
    *ev = json!({"StubInfo": stub, "StubImageIdentifier": ident,
                        "LoaderInfo": host.efi_string("LoaderInfo")});
    let Some(stub) = stub.filter(|stub| !stub.is_empty()) else {
        return Ok((
            "fail",
            "the kernel was not started by systemd-stub: this boot did not use a UKI, so the \
                      initramfs and command line were not covered by the kernel image signature"
                .into(),
        ));
    };
    let uki = find_booted_uki(host, ident.as_deref().unwrap_or_default());
    ev["uki_file"] = json!(uki);
    let Some(uki) = uki else {
        return Ok((
            "pass",
            format!(
            "booted through systemd-stub ({stub}); the UKI file is not readable from here, so its \
             sections and signature were not re-checked"
        ),
        ));
    };
    let cert = truthy(&policy.uki_cert).then(|| host.path(&shown(&policy.uki_cert)));
    let file = verify_uki(probe, &uki, cert.as_deref(), None)?;
    ev["file_checks"] = file.checks_json();
    if let Some(baked) = &file.baked_cmdline {
        let running = norm_cmdline(&host.cmdline());
        let is_baked = running == *baked || running.starts_with(&format!("{baked} "));
        ev["cmdline_is_baked"] = json!(is_baked);
        if !is_baked {
            return Ok((
                "fail",
                "the running command line is not the one baked into the booted UKI".into(),
            ));
        }
    }
    let failed = file.failed();
    if !failed.is_empty() {
        return Ok((
            "fail",
            format!("the booted UKI failed: {}", failed.join(", ")),
        ));
    }
    let signature = file.checks.iter().find(|check| check.0 == "uki-signature");
    let note = match signature.map(|check| check.1) {
        Some("pass") => "its signature verifies against [security.boot_chain].uki_cert",
        Some("inactive") => {
            "no uki_cert is configured, so the signature was accepted by firmware only"
        }
        _ => "sbverify is missing, so the signature was accepted by firmware only",
    };
    Ok((
        "pass",
        format!("booted through systemd-stub ({stub}) with the baked command line; {note}"),
    ))
}

fn check_composefs(host: &Host, conf: &PrepareRoot, ev: &mut Value) -> Boundary {
    let mount = host.root_mount();
    let mode = conf.mode.as_str();
    *ev = json!({"configured_mode": mode, "config_file": conf.path, "root_mount": mount,
                        "booted_keys": booted_keys(host)});
    if matches!(mode, "off" | "unset") {
        return Ok((
            "inactive",
            format!("prepare-root.conf does not enable composefs (enabled = {mode})"),
        ));
    }
    if mode == "unparseable" {
        return Ok((
            "fail",
            format!("prepare-root.conf could not be parsed: {}", conf.error),
        ));
    }
    let Some(mount) = mount else {
        return Ok(("unmeasurable", "the mount table is not readable".into()));
    };
    let field = |key: &str| mount[key].as_str().unwrap_or_default();
    let (fstype, source) = (field("fstype"), field("source"));
    let verity = field("super_opts")
        .split(',')
        .any(|opt| opt == "verity=require");
    let is_composefs = fstype == "composefs" || (fstype == "overlay" && source == "composefs");
    let measured = match (is_composefs, verity) {
        (false, _) => "not-composefs",
        (true, true) => "verity",
        (true, false) => "no-verity",
    };
    ev["measured_mode"] = json!(measured);
    if !is_composefs {
        return Ok((
            "fail",
            format!("composefs is configured (enabled = {mode}) but / is {fstype} on {source}"),
        ));
    }
    if matches!(mode, "verity" | "signed") && !verity {
        return Ok(("fail", format!(
            "enabled = {mode} is configured but the composefs root is mounted without verity=require"
        )));
    }
    Ok((
        "pass",
        format!("/ is a composefs mount ({measured}), matching enabled = {mode}"),
    ))
}

fn check_commit_signature(host: &Host, conf: &PrepareRoot, ev: &mut Value) -> Boundary {
    let keys = booted_keys(host);
    *ev = json!({"configured_mode": conf.mode, "keypath": or_null(&conf.keypath),
                    "booted_keys": keys});
    if keys.contains("composefs.signed") {
        return Ok((
            "pass",
            "ostree-prepare-root recorded a verified commit signature for this boot".into(),
        ));
    }
    if conf.mode == "signed" || !conf.keypath.is_empty() {
        return Ok((
            "fail",
            "a commit signature is configured but this boot did not record one".into(),
        ));
    }
    Ok(("inactive", format!(
        "no commit signature is configured (enabled = {}, no keypath): the composefs image digest is \
         not bound to a signed OSTree commit, so a signed UKI does not extend to the deployed commit",
        conf.mode
    )))
}

fn booted_deployment(host: &Host) -> Option<String> {
    let karg = host.karg("ostree").filter(|karg| !karg.is_empty())?;
    let link = host.path(&format!("/sysroot/{}", karg.trim_start_matches('/')));
    let Ok(target) = std::fs::read_link(&link) else {
        let real = Path::new(&link)
            .is_dir()
            .then(|| Path::new(&link).canonicalize());
        return Some(real?.ok()?.to_string_lossy().into_owned());
    };
    let target = target.to_string_lossy();
    Some(if target.starts_with('/') {
        host.path(&format!("/sysroot/{}", target.trim_start_matches('/')))
    } else {
        normalize(&format!("{link}/../{target}"))
    })
}

/// The digest the OSTree commit records for its composefs image, and where it came from or why not.
fn expected_digest(host: &Host, probe: &Probe, deploy: &str) -> Outcome<(Option<String>, String)> {
    let name = deploy.rsplit('/').next().unwrap_or_default();
    let commit = name.split('.').next().unwrap_or_default();
    let Some(tool) = probe.which("ostree") else {
        return Ok((None, "ostree not available".into()));
    };
    let is_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    if commit.len() != 64 || !commit.bytes().all(is_hex) {
        let why = "deployment directory is not named by a commit";
        return Ok((None, why.into()));
    }
    let short = &commit[..12];
    let done = run(
        &tool,
        &[
            &format!("--repo={}", host.path("/sysroot/ostree/repo")),
            "show",
            "--print-metadata-key=ostree.composefs.digest.v0",
            commit,
        ],
    )?;
    if !done.status.success() {
        let why = format!("commit {short} carries no ostree.composefs.digest.v0");
        return Ok((None, why));
    }
    // GVariant text: [byte 0x3d, 0x24, …]
    let text = String::from_utf8_lossy(&done.stdout).into_owned();
    let bytes: Vec<_> = regex::Regex::new("0x([0-9a-fA-F]{2})")?
        .captures_iter(&text)
        .map(|found| found[1].to_lowercase())
        .collect();
    if bytes.len() != 32 {
        let why = format!("unreadable ostree.composefs.digest.v0 on commit {short}");
        return Ok((None, why));
    }
    Ok((Some(bytes.concat()), format!("commit {short} metadata")))
}

fn object_sample(value: &Value) -> i64 {
    match value {
        _ if !truthy(value) => 0,
        Value::Bool(_) => 1,
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64))
            .unwrap_or(DEFAULT_OBJECT_SAMPLE),
        Value::String(text) => text.trim().parse().unwrap_or(DEFAULT_OBJECT_SAMPLE),
        _ => DEFAULT_OBJECT_SAMPLE,
    }
}

fn check_fsverity(
    host: &Host,
    conf: &PrepareRoot,
    policy: &Policy,
    probe: &Probe,
    ev: &mut Value,
) -> Boundary {
    let mode = conf.mode.as_str();
    let kernel_fsverity = Path::new(&host.path("/sys/fs/fsverity")).is_dir();
    *ev = json!({"configured_mode": mode, "kernel_fsverity": kernel_fsverity.then_some(true)});
    if !matches!(mode, "verity" | "signed") {
        return Ok((
            "inactive",
            format!("fs-verity is not required by enabled = {mode}"),
        ));
    }
    let deploy = booted_deployment(host);
    ev["deployment"] = json!(deploy);
    let Some(deploy) = deploy else {
        return Ok((
            "unmeasurable",
            "the booted deployment could not be located from the ostree= argument".into(),
        ));
    };
    let image = format!("{}/.ostree.cfs", deploy.trim_end_matches('/'));
    if !Path::new(&image).is_file() {
        return Ok((
            "unmeasurable",
            "no .ostree.cfs in the booted deployment (not readable, or not a composefs deployment)"
                .into(),
        ));
    }
    let (got, method) = probe.measure(Path::new(&image));
    ev["image"] = json!(image);
    ev["image_digest"] = json!(got);
    ev["method"] = json!(method);
    let Some(got) = got else {
        if method == "not-enabled" {
            return Ok(("fail", "the booted composefs image has no fs-verity digest: its content is not kernel-verified".into()));
        }
        return Ok((
            "unmeasurable",
            format!("the composefs image could not be measured ({method})"),
        ));
    };
    let (want, source) = expected_digest(host, probe, &deploy)?;
    ev["expected_digest"] = json!(want);
    ev["expected_source"] = json!(source);
    if want.as_ref().is_some_and(|want| *want != got) {
        return Ok((
            "fail",
            format!("the composefs image digest does not match the one in the {source}"),
        ));
    }
    let store = host.path("/sysroot/ostree/repo/objects");
    let sample = object_sample(&policy.object_sample);
    let objects = verify_objects(probe, &image, &store, sample)?;
    let mut kept = Map::new();
    for key in "status detail checked kernel_measured objects_total method".split(' ') {
        kept.insert(key.into(), objects[key].clone());
    }
    let objects_detail = objects["detail"].as_str().unwrap_or_default();
    if objects["status"] == "fail" {
        let bad = objects["bad"].as_array().into_iter().flatten().take(8);
        kept.insert("bad".into(), bad.cloned().collect());
        ev["objects"] = Value::Object(kept);
        return Ok(("fail", format!("backing objects: {objects_detail}")));
    }
    ev["objects"] = Value::Object(kept);
    let bound = if want.is_some() {
        format!("and matches the {source}")
    } else {
        format!("(no expected digest to compare: {source})")
    };
    let detail = format!(
        "composefs image digest {} measured by {method} {bound}; {objects_detail}",
        got.get(..16).unwrap_or(&got)
    );
    if method != "kernel-ioctl" {
        return Ok((
            "unmeasurable",
            format!("{detail} -- a userspace recompute is not kernel enforcement"),
        ));
    }
    Ok(("pass", detail))
}

/// Out-of-tree module signing (MOK) is a separate trust path: it decides which kernel modules load,
/// not what the boot chain verified. Reported for context, never part of the chain verdict.
fn module_signing(host: &Host) -> Value {
    let enforce = match host
        .trimmed("/sys/module/module/parameters/sig_enforce")
        .as_str()
    {
        "Y" => Some(true),
        "N" => Some(false),
        _ => None,
    };
    let mok = host
        .has_efi()
        .then(|| host.efivar("MokListRT", EFI_SHIM).is_some());
    json!({"sig_enforce": enforce, "karg": host.karg("module.sig_enforce"), "mok_list_present": mok,
           "note": "separate from the boot chain; see the kernel-module signature checks"})
}

/// The whole report, and its text form.
fn build_report(host: &Host, probe: &Probe) -> Outcome<(Value, String)> {
    let substrate = host.substrate();
    let real = substrate == "bootc-ostree";
    let conf = prepare_root_conf(host);
    let policy = load_policy(host)?;
    let mut rows = Vec::new();
    for name in BOUNDARIES {
        let mut ev = json!({});
        let result = match name {
            "secure_boot" => check_secure_boot(host, &mut ev),
            "uki" => check_uki(host, &policy, probe, &mut ev),
            "composefs" => check_composefs(host, &conf, &mut ev),
            "commit_signature" => check_commit_signature(host, &conf, &mut ev),
            _ => check_fsverity(host, &conf, &policy, probe, &mut ev),
        };
        // A probe defect is "not measured", never a silent pass and never a failure of the others.
        let (mut status, mut detail) = result.unwrap_or_else(|error| {
            ev = json!({});
            let detail = format!("the probe itself failed: {error}");
            ("unmeasurable", detail)
        });
        // The ostree boundaries describe a deployment a host off bootc does not have.
        let ostree = !matches!(name, "secure_boot" | "uki");
        if !real && ostree && matches!(status, "fail" | "unmeasurable") {
            ev["substrate_status"] = json!(status);
            status = "not-applicable";
            detail = format!("not a booted bootc/ostree deployment ({detail})");
        }
        rows.push((name, status, detail, ev));
    }
    let status = |name: &str| rows.iter().find(|row| row.0 == name).map(|row| row.1);
    let require = &policy.require;
    let unknown: BTreeSet<_> = require
        .iter()
        .filter(|name| status(name).is_none())
        .collect();
    let mut failed = Vec::new();
    let mut unmeasured = Vec::new();
    for name in require {
        match status(name) {
            // An unknown or switched-off requirement is a failure, not a pass by absence.
            None | Some("fail" | "inactive") => failed.push(name.as_str()),
            Some("unmeasurable") => unmeasured.push(name.as_str()),
            Some(_) => {}
        }
    }
    let verdict = if !real {
        "substrate-only"
    } else if !failed.is_empty() || (truthy(&policy.strict) && !unmeasured.is_empty()) {
        "fail"
    } else if !unmeasured.is_empty() {
        "degraded"
    } else {
        "pass"
    };
    let label = (!real).then(|| {
        format!(
            "SUBSTRATE-ONLY OBSERVATION ({substrate}): not evidence about a deployed bootc host"
        )
    });
    let kernel = or_null(&host.trimmed("/proc/sys/kernel/osrelease"));
    let modules = module_signing(host);

    let or_dash = |names: String| if names.is_empty() { "-".into() } else { names };
    let mut text = String::new();
    if let Some(label) = &label {
        writeln!(text, "[boot-chain] {label}")?;
    }
    writeln!(
        text,
        "[boot-chain] substrate={substrate} kernel={} required={} strict={}",
        shown(&kernel),
        or_dash(require.join(",")),
        shown(&policy.strict)
    )?;
    for (name, status, detail, _) in &rows {
        let mark = [" ", "*"][usize::from(require.iter().any(|wanted| wanted == name))];
        let status = status.to_uppercase();
        writeln!(text, "[boot-chain] {mark}{name:<17} {status:<14} {detail}")?;
    }
    writeln!(
        text,
        "[boot-chain]  module_signing    (separate)     sig_enforce={} karg={} mok_list={}",
        shown(&modules["sig_enforce"]),
        shown(&modules["karg"]),
        shown(&modules["mok_list_present"])
    )?;
    for name in &unknown {
        writeln!(
            text,
            "[boot-chain] ERROR: [security.boot_chain].require names an unknown boundary: {name}"
        )?;
    }
    writeln!(
        text,
        "[boot-chain] verdict={verdict} failed={} unmeasured={}",
        or_dash(failed.join(",")),
        or_dash(unmeasured.join(","))
    )?;

    let boundaries: Map<_, _> = rows
        .iter()
        .map(|(name, status, detail, ev)| {
            let row = json!({"status": status, "detail": detail, "evidence": ev});
            ((*name).to_owned(), row)
        })
        .collect();
    let report = json!({
        "tool": "mios-boot-chain-verify", "substrate": substrate, "substrate_only": !real,
        "label": label, "kernel": kernel,
        "policy": {"require": require, "strict": policy.strict, "uki_cert": policy.uki_cert,
                   "object_sample": policy.object_sample, "source": policy.source},
        "unknown_required": unknown, "boundaries": boundaries, "module_signing": modules,
        "required_failed": failed, "required_unmeasured": unmeasured, "verdict": verdict,
    });
    Ok((report, text))
}

// ---- CLI ----

const USAGE: &str = "\
usage: mios-boot-chain-verify report [--root ROOT] [--json] [--enforce] [--userspace-digest]
       mios-boot-chain-verify objects --image IMAGE --basedir BASEDIR [--sample N] [--userspace-digest] [--json]
       mios-boot-chain-verify uki-verify --uki UKI [--cert CERT] [--expect-cmdline-file FILE] [--json]
       mios-boot-chain-verify digest [--userspace-digest] FILE
";
const HELP: &str = "
Measure each boot trust boundary separately and report what was verified.

  report      measure every boot trust boundary; --enforce exits 1 when one in
              [security.boot_chain].require does not hold on a bootc host
  objects     compare a composefs image's backing objects to their recorded digests
              (--sample 0 = all)
  uki-verify  check a UKI's sections, baked command line and signature
  digest      print a file's fs-verity sha256 digest

  --userspace-digest  recompute fs-verity digests where the kernel cannot measure them;
                      report never counts such a result as a pass
";

/// The options given, or None when help was asked for. A name ending in "=" takes a value.
fn parse_options(
    args: &[String],
    known: &[&str],
) -> Result<Option<HashMap<String, String>>, String> {
    let mut found = HashMap::new();
    let mut rest = args.iter();
    let mut only_files = false;
    while let Some(arg) = rest.next() {
        if !only_files && matches!(arg.as_str(), "-h" | "--help") {
            return Ok(None);
        }
        if !only_files && arg == "--" {
            only_files = true;
            continue;
        }
        if only_files || !arg.starts_with('-') || arg == "-" {
            if !known.contains(&"FILE") || found.insert("FILE".into(), arg.clone()).is_some() {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let value = if known.contains(&name) {
            if inline.is_some() {
                return Err(format!("argument {name}: ignored explicit argument"));
            }
            String::new()
        } else if known.contains(&format!("{name}=").as_str()) {
            let is_value = |next: &&String| {
                !next.starts_with('-') || *next == "-" || next.parse::<f64>().is_ok()
            };
            inline
                .or_else(|| rest.next().filter(is_value).cloned())
                .ok_or_else(|| format!("argument {name}: expected one argument"))?
        } else {
            return Err(format!("unrecognized arguments: {arg}"));
        };
        found.insert(name.to_owned(), value);
    }
    Ok(Some(found))
}

fn exit_code(status: &str) -> i32 {
    match status {
        "pass" => 0,
        "fail" => 1,
        _ => 3,
    }
}

fn pretty(value: &Value) -> Outcome<String> {
    Ok(Json::parse(&value.to_string())?.pretty(2, true, true) + "\n")
}

/// (exit code, stdout) of a subcommand; Err is a command that could not run.
fn command(name: &str, opts: &HashMap<String, String>) -> Outcome<(i32, String)> {
    let get = |key: &str| opts.get(key).map(String::as_str);
    let has = |key: &str| opts.contains_key(key);
    let probe = Probe::new(has("--userspace-digest"));
    let mut text = String::new();
    match name {
        "report" => {
            let host = Host::new(get("--root").unwrap_or("/"))?;
            let (report, lines) = build_report(&host, &probe)?;
            let code = i32::from(has("--enforce") && report["verdict"] == "fail");
            Ok((
                code,
                if has("--json") {
                    pretty(&report)?
                } else {
                    lines
                },
            ))
        }
        "objects" => {
            let sample = get("--sample").unwrap_or("0").trim().parse()?;
            let (image, basedir) = (get("--image"), get("--basedir"));
            let res = verify_objects(
                &probe,
                image.unwrap_or_default(),
                basedir.unwrap_or_default(),
                sample,
            )?;
            let field = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
            let status = field(&res, "status");
            if has("--json") {
                text = pretty(&res)?;
            } else {
                let detail = field(&res, "detail");
                let shouted = status.to_uppercase();
                writeln!(text, "[boot-chain] backing-objects {shouted} {detail}")?;
                for bad in res["bad"].as_array().into_iter().flatten().take(20) {
                    let (path, object) = (field(bad, "path"), field(bad, "object"));
                    let reason = field(bad, "reason");
                    writeln!(text, "[boot-chain]   {path} -> {object}: {reason}")?;
                }
            }
            Ok((exit_code(&status), text))
        }
        "uki-verify" => {
            let expect = get("--expect-cmdline-file")
                .filter(|path| !path.is_empty())
                .map(|path| {
                    std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))
                })
                .transpose()?;
            let uki = get("--uki").unwrap_or_default();
            let res = verify_uki(&probe, uki, get("--cert"), expect.as_deref())?;
            if has("--json") {
                let mut value = json!({"uki": uki, "checks": res.checks_json(),
                                       "status": res.status(), "failed_boundaries": res.failed()});
                if let Some(baked) = &res.baked_cmdline {
                    value["baked_cmdline"] = json!(baked);
                }
                text = pretty(&value)?;
            } else {
                for (name, status, detail) in &res.checks {
                    let status = status.to_uppercase();
                    writeln!(text, "[boot-chain] {name:<14} {status:<12} {detail}")?;
                }
            }
            Ok((exit_code(res.status()), text))
        }
        _ => {
            let file = get("FILE").unwrap_or_default();
            let (digest, method) = probe.measure(Path::new(file));
            let Some(digest) = digest else {
                eprintln!("mios-boot-chain-verify: {file}: {method}");
                return Ok((3, text));
            };
            Ok((0, format!("{digest}  {file}  ({method})\n")))
        }
    }
}

/// A reader that went away or a full disk must not change the exit code: it is the boot verdict.
fn emit(text: &str) {
    let mut out = std::io::stdout();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

fn main(args: &[String]) -> i32 {
    let refuse = |why: String| {
        eprintln!("{USAGE}mios-boot-chain-verify: error: {why}");
        2
    };
    let Some((name, rest)) = args.split_first() else {
        return refuse("a subcommand is required".into());
    };
    // (options, those that must be given)
    let (known, required): (&[&str], &[&str]) = match name.as_str() {
        "-h" | "--help" => {
            emit(&format!("{USAGE}{HELP}"));
            return 0;
        }
        "report" => (
            &["--root=", "--json", "--enforce", "--userspace-digest"],
            &[],
        ),
        "objects" => (
            &[
                "--image=",
                "--basedir=",
                "--sample=",
                "--userspace-digest",
                "--json",
            ],
            &["--image", "--basedir"],
        ),
        "uki-verify" => (
            &["--uki=", "--cert=", "--expect-cmdline-file=", "--json"],
            &["--uki"],
        ),
        "digest" => (&["FILE", "--userspace-digest"], &["FILE"]),
        _ => return refuse(format!("unknown subcommand: {name}")),
    };
    let opts = match parse_options(rest, known) {
        Ok(Some(opts)) => opts,
        Ok(None) => {
            emit(&format!("{USAGE}{HELP}"));
            return 0;
        }
        Err(why) => return refuse(why),
    };
    if let Some(missing) = required.iter().find(|key| !opts.contains_key(**key)) {
        return refuse(format!("the following argument is required: {missing}"));
    }
    if let Some(sample) = opts.get("--sample") {
        if sample.trim().parse::<i64>().is_err() {
            return refuse(format!("argument --sample: invalid int value: {sample:?}"));
        }
    }
    match command(name, &opts) {
        Ok((code, text)) => {
            emit(&text);
            code
        }
        Err(error) => {
            eprintln!("mios-boot-chain-verify: {name} failed: {error}");
            // For report, 1 means "measured and does not hold", so a report that broke is 3.
            if name == "report" {
                3
            } else {
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "abababababababababababababababababababababababababababababababab";
    /// GLib's own bytes for {'composefs': <true>, 'composefs.signed': <[byte 1,2,3]>,
    /// 'backing-root-device-inode': <(uint64 7, uint64 9)>, 'root.transient': <false>}.
    const SIGNED: &str = "636f6d706f736566730000000000000001006\
        20a00000000636f6d706f736566732e7369676e6564000000000000000001020300617911006261636b696e672d72\
        6f6f742d6465766963652d696e6f6465000000000000000700000000000000090000000000000000287474291a000\
        0726f6f742e7472616e7369656e7400000000620f14376e84";

    fn unhex(text: &str) -> Vec<u8> {
        let digit = |at: usize| u8::from_str_radix(&text[at..at + 2], 16).unwrap();
        (0..text.len()).step_by(2).map(digit).collect()
    }

    fn write(root: &Path, rel: &str, data: impl AsRef<[u8]>) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    fn command_stub(root: &Path, name: &str, script: &str) {
        write(
            root,
            &format!("bin/{name}"),
            format!("#!/bin/sh\n{script}\n"),
        );
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(root.join("bin").join(name), mode).unwrap();
    }

    fn utf16(text: &str) -> Vec<u8> {
        let units = text.encode_utf16().flat_map(u16::to_le_bytes);
        [7, 0, 0, 0].into_iter().chain(units).collect()
    }

    /// A bootc host root whose required boundaries hold, with a SIMULATED kernel probe.
    fn fixture() -> (tempfile::TempDir, Probe) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let deploy = format!("sysroot/ostree/deploy/default/deploy/{COMMIT}.0");
        write(
            root,
            "usr/lib/ostree/prepare-root.conf",
            "[composefs]\nenabled = verity\n",
        );
        write(
            root,
            "proc/cmdline",
            "ostree=/ostree/boot.1/default/cd/0 rw quiet\n",
        );
        write(
            root,
            "proc/self/mountinfo",
            "30 1 0:27 / / ro,relatime - overlay composefs ro,lowerdir+=/x,verity=require\n",
        );
        write(root, "run/ostree-booted", b"composefs\0");
        write(root, &format!("{deploy}/.ostree.cfs"), "image");
        write(root, "sysroot/ostree/repo/objects/aa/one.file", "one");
        std::fs::create_dir_all(root.join("sysroot/ostree/boot.1/default/cd")).unwrap();
        let link = root.join("sysroot/ostree/boot.1/default/cd/0");
        std::os::unix::fs::symlink(format!("../../../deploy/default/deploy/{COMMIT}.0"), link)
            .unwrap();

        let object = userspace_digest(&root.join("sysroot/ostree/repo/objects/aa/one.file"));
        let dump = format!(
            "echo '/ 0 40755 2 0 0 0 0.0 - - -'\necho '/a 3 100644 1 0 0 0 0.0 aa/one.file - {}'",
            object.unwrap()
        );
        command_stub(root, "composefs-info", &dump);
        let image = userspace_digest(&root.join(deploy).join(".ostree.cfs")).unwrap();
        let bytes: String = unhex(&image)
            .iter()
            .map(|b| format!("0x{b:02x}, "))
            .collect();
        command_stub(root, "ostree", &format!("echo '[byte {bytes}]'"));
        let probe = Probe {
            kernel: |path| userspace_digest(path).map_err(|error| error.to_string()),
            userspace: false,
            path: root.join("bin").into(),
        };
        (dir, probe)
    }

    /// (verdict, required_failed, the named boundary's "status: detail").
    fn measured(dir: &tempfile::TempDir, probe: &Probe, name: &str) -> (String, Value, String) {
        let host = Host::new(dir.path().to_str().unwrap()).unwrap();
        let report = build_report(&host, probe).unwrap().0;
        let row = &report["boundaries"][name];
        (
            shown(&report["verdict"]),
            report["required_failed"].clone(),
            format!("{}: {}", shown(&row["status"]), shown(&row["detail"])),
        )
    }

    #[test]
    fn digests_match_the_python_tool() {
        let dir = tempfile::tempdir().unwrap();
        for (size, want) in [
            (
                0,
                "3d248ca542a24fc62d1c43b916eae5016878e2533c88238480b26128a1f1af95",
            ),
            (
                1,
                "9845e616f7d2f7a1cd6742f0546a36d2e74d4eb8ae7d9bdc0b0df982c27861b7",
            ),
            (
                4096,
                "3fd7a78101899a79cd337b1b4e5414be8bcb376b133370156ef6e65026d930ed",
            ),
            (
                4097,
                "7319937c445f61df1a8f310eb4d6da157618d80713972a78d70a7528fc1a6f32",
            ),
            (
                524289,
                "a7abb76568871169a79104d00679fae6521dfdb2a2648e380c02b10e96e217ff",
            ),
        ] {
            write(dir.path(), "f", vec![b'A'; size]);
            assert_eq!(userspace_digest(&dir.path().join("f")).unwrap(), want);
        }
    }

    #[test]
    fn a_sound_boot_passes_and_each_breach_fails_at_its_boundary() {
        let (dir, probe) = fixture();
        let (verdict, failed, row) = measured(&dir, &probe, "fsverity");
        assert_eq!((verdict.as_str(), failed), ("pass", json!([])), "{row}");
        assert!(row.contains("matches the commit abababababab metadata; 1 backing object(s)"));
        let evidence = |probe: &Probe| {
            let host = Host::new(dir.path().to_str().unwrap()).unwrap();
            build_report(&host, probe).unwrap().0["boundaries"]["fsverity"]["evidence"].clone()
        };
        let image = format!("sysroot/ostree/deploy/default/deploy/{COMMIT}.0/.ostree.cfs");
        let digest = userspace_digest(&dir.path().join(&image)).unwrap();
        assert_eq!(evidence(&probe)["image_digest"], json!(digest));
        assert_eq!(evidence(&probe)["objects"]["checked"], 1);
        let store = dir.path().join("sysroot/ostree/repo/objects");
        let objects = || verify_objects(&probe, &image, store.to_str().unwrap(), 0).unwrap();
        assert_eq!(
            (&objects()["status"], &objects()["bad"]),
            (&json!("pass"), &json!([]))
        );

        let fsverity = json!(["fsverity"]);
        write(dir.path(), "sysroot/ostree/repo/objects/aa/one.file", "two");
        let (verdict, failed, row) = measured(&dir, &probe, "fsverity");
        assert_eq!((verdict.as_str(), &failed), ("fail", &fsverity));
        assert_eq!(
            row,
            "fail: backing objects: 1 of 1 backing object(s) do not match the image"
        );
        let found = objects();
        assert_eq!(found["boundary"], "backing-objects");
        assert_eq!(
            (&found["status"], &found["bad"][0]["reason"]),
            (&json!("fail"), &json!("digest mismatch"))
        );
        assert_ne!(found["bad"][0]["expected"], found["bad"][0]["measured"]);
        std::fs::remove_file(store.join("aa/one.file")).unwrap();
        assert_eq!(
            (&objects()["status"], &objects()["bad"][0]["reason"]),
            (&json!("fail"), &json!("missing"))
        );

        command_stub(
            dir.path(),
            "ostree",
            &format!("echo '[byte {}]'", "0x00, ".repeat(32)),
        );
        let (verdict, failed, row) = measured(&dir, &probe, "fsverity");
        assert_eq!((verdict.as_str(), &failed), ("fail", &fsverity));
        assert!(row.starts_with("fail: the composefs image digest does not match"));

        let unsealed = Probe {
            kernel: |_| Err("not-enabled".into()),
            ..probe
        };
        let (verdict, failed, row) = measured(&dir, &unsealed, "fsverity");
        assert_eq!((verdict.as_str(), &failed), ("fail", &fsverity));
        assert!(row.ends_with("its content is not kernel-verified"));

        let xfs = "30 1 253:0 / / rw - xfs /dev/mapper/root rw\n";
        write(dir.path(), "proc/self/mountinfo", xfs);
        let (_, failed, row) = measured(&dir, &unsealed, "composefs");
        assert_eq!(failed, json!(["composefs", "fsverity"]));
        assert!(row.ends_with("(enabled = verity) but / is xfs on /dev/mapper/root"));

        let report = |json: bool| {
            let root = dir.path().to_str().unwrap().to_owned();
            let mut opts =
                HashMap::from([("--root".into(), root), ("--enforce".into(), "".into())]);
            opts.extend(json.then(|| ("--json".into(), "".into())));
            command("report", &opts).unwrap()
        };
        assert_eq!(report(true).0, 1);

        // Off a bootc boot the same breaches are not this host's to fail.
        std::fs::remove_file(dir.path().join("run/ostree-booted")).unwrap();
        let (verdict, failed, row) = measured(&dir, &unsealed, "composefs");
        assert_eq!((verdict.as_str(), failed), ("substrate-only", json!([])));
        assert!(row.starts_with("not-applicable: "));
        write(
            dir.path(),
            "proc/sys/kernel/osrelease",
            "6.6.87.2-microsoft-standard-WSL2\n",
        );
        let (code, text) = report(true);
        let shown: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((code, &shown["substrate"]), (0, &json!("wsl")));
        assert_eq!(shown["substrate_only"], true);
        assert!(shown["label"].as_str().unwrap().contains("SUBSTRATE-ONLY"));
        let evidence = &shown["boundaries"]["composefs"]["evidence"];
        assert_eq!(evidence["substrate_status"], "fail");
        let text = report(false).1;
        assert!(text.starts_with("[boot-chain] SUBSTRATE-ONLY OBSERVATION (wsl)"));
    }

    #[test]
    fn a_mount_without_verity_and_secure_boot_in_setup_mode_fail() {
        let (dir, probe) = fixture();
        let mount = "30 1 0:27 / / ro - overlay composefs ro,lowerdir+=/x\n";
        write(dir.path(), "proc/self/mountinfo", mount);
        let (verdict, failed, row) = measured(&dir, &probe, "composefs");
        assert_eq!((verdict.as_str(), failed), ("fail", json!(["composefs"])));
        assert!(row.ends_with("mounted without verity=require"));

        for (secure, setup, want) in [(1, 0, "pass"), (1, 1, "fail"), (0, 0, "fail")] {
            for (name, value) in [("SecureBoot", secure), ("SetupMode", setup)] {
                let var = format!("sys/firmware/efi/efivars/{name}-{EFI_GLOBAL}");
                write(dir.path(), &var, [6, 0, 0, 0, value]);
            }
            let row = measured(&dir, &probe, "secure_boot").2;
            assert!(row.starts_with(want), "{secure} {setup}: {row}");
        }
    }

    /// The policy, as the host sets it.
    fn require(dir: &tempfile::TempDir, names: &[&str], strict: bool) {
        let text = format!("[security.boot_chain]\nrequire = {names:?}\nstrict = {strict}\n");
        write(dir.path(), "etc/mios/mios.toml", text);
    }

    #[test]
    fn a_required_boundary_holds_only_when_it_was_measured_to() {
        let conf = "etc/ostree/prepare-root.conf";
        let verity = "overlay composefs ro,lowerdir+=/x,verity=require";
        let plain = "overlay composefs ro,lowerdir+=/x";
        let xfs = "xfs /dev/mapper/root rw";
        for (mode, mount, want, verdict) in [
            ("verity", verity, "pass", "pass"),
            ("verity", plain, "fail", "fail"),
            ("verity", xfs, "fail", "fail"),
            ("yes", plain, "pass", "pass"),
            ("yes", xfs, "fail", "fail"),
            // Switched off is not passed.
            ("off", xfs, "inactive", "fail"),
            ("signed", plain, "fail", "fail"),
        ] {
            let (dir, probe) = fixture();
            require(&dir, &["composefs"], false);
            write(dir.path(), conf, format!("[composefs]\nenabled = {mode}\n"));
            let line = format!("30 1 0:27 / / ro,relatime - {mount}\n");
            write(dir.path(), "proc/self/mountinfo", line);
            let (got, _, row) = measured(&dir, &probe, "composefs");
            assert!(row.starts_with(want), "{mode} {mount}: {row}");
            assert_eq!(got, verdict, "{mode} {mount}: {row}");
        }

        let both = &["secure_boot", "uki"][..];
        for (secure, stub, names, strict, want, verdict, failed) in [
            (
                Some(1),
                true,
                both,
                false,
                ["pass", "pass"],
                "pass",
                &[][..],
            ),
            (
                Some(0),
                true,
                &both[..1],
                false,
                ["fail", "pass"],
                "fail",
                &both[..1],
            ),
            // A signed boot does not stand in for the UKI.
            (
                Some(1),
                false,
                both,
                false,
                ["pass", "fail"],
                "fail",
                &both[1..],
            ),
            (
                None,
                false,
                &both[..1],
                false,
                ["unmeasurable"; 2],
                "degraded",
                &[],
            ),
            (
                None,
                false,
                &both[..1],
                true,
                ["unmeasurable"; 2],
                "fail",
                &[],
            ),
        ] {
            let (dir, probe) = fixture();
            require(&dir, names, strict);
            let set = |name: &str, guid: &str, data: Vec<u8>| {
                let path = format!("sys/firmware/efi/efivars/{name}-{guid}");
                write(dir.path(), &path, data);
            };
            if let Some(secure) = secure {
                set("SecureBoot", EFI_GLOBAL, vec![7, 0, 0, 0, secure]);
                set("SetupMode", EFI_GLOBAL, vec![7, 0, 0, 0, 0]);
            }
            if stub {
                set("StubInfo", EFI_LOADER, utf16("systemd-stub 257\0"));
            }
            for (name, want) in both.iter().zip(want) {
                let (got, found, row) = measured(&dir, &probe, name);
                assert!(row.starts_with(want), "{secure:?} {stub}: {row}");
                assert_eq!(
                    (&*got, found),
                    (verdict, json!(failed)),
                    "{secure:?} {stub}"
                );
            }
        }

        let signed = "enabled = signed\nkeypath = /etc/ostree/key.pub";
        let unsigned =
            "inactive: no commit signature is configured (enabled = verity, no keypath): \
             the composefs image digest is not bound to a signed OSTree commit";
        for (settings, recorded, wanted, want, verdict) in [
            ("enabled = verity", false, "composefs", unsigned, "pass"),
            (
                "enabled = verity",
                false,
                "commit_signature",
                unsigned,
                "fail",
            ),
            (signed, true, "commit_signature", "pass: ", "pass"),
            (signed, false, "commit_signature", "fail: ", "fail"),
        ] {
            let (dir, probe) = fixture();
            require(&dir, &[wanted], false);
            write(dir.path(), conf, format!("[composefs]\n{settings}\n"));
            if recorded {
                write(dir.path(), "run/ostree-booted", unhex(SIGNED));
            }
            let (got, _, row) = measured(&dir, &probe, "commit_signature");
            assert!(row.starts_with(want), "{settings} {recorded}: {row}");
            assert_eq!(got, verdict, "{settings} {recorded}");
        }
    }

    #[test]
    fn a_broken_probe_is_neither_a_pass_nor_a_breach() {
        let (dir, probe) = fixture();
        write(dir.path(), "bin/ostree", "#!/nonexistent/sh\n");
        let (verdict, failed, row) = measured(&dir, &probe, "fsverity");
        assert_eq!((verdict.as_str(), failed), ("degraded", json!([])));
        assert!(
            row.starts_with("unmeasurable: the probe itself failed"),
            "{row}"
        );
        assert!(measured(&dir, &probe, "composefs").2.starts_with("pass: "));
    }

    #[test]
    fn the_shipped_policy_names_boundaries_the_image_asks_for() {
        let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let host = Host::new(tree.canonicalize().unwrap().to_str().unwrap()).unwrap();
        let policy = load_policy(&host).unwrap();
        assert_eq!(policy.source, "/usr/share/mios/mios.toml");
        assert!(!policy.require.is_empty());
        for name in &policy.require {
            assert!(BOUNDARIES.contains(&name.as_str()), "{name}");
        }
        assert_eq!(prepare_root_conf(&host).mode, "verity");
    }

    #[test]
    fn a_userspace_recompute_is_never_a_pass() {
        let (dir, probe) = fixture();
        let without = Probe {
            kernel: |_| Err("unsupported".into()),
            ..probe
        };
        let (verdict, _, row) = measured(&dir, &without, "fsverity");
        assert_eq!(verdict, "degraded");
        assert!(row.starts_with("unmeasurable: "), "{row}");
        let probe = Probe {
            userspace: true,
            ..without
        };
        let (verdict, _, row) = measured(&dir, &probe, "fsverity");
        assert_eq!(verdict, "degraded");
        assert!(row.starts_with("unmeasurable: ") && row.ends_with("not kernel enforcement"));
        let strict = "[security.boot_chain]\nstrict = true\n";
        write(dir.path(), "etc/mios/mios.toml", strict);
        assert_eq!(measured(&dir, &probe, "fsverity").0, "fail");
    }

    #[test]
    fn unknown_or_unset_requirements_fail() {
        let (dir, probe) = fixture();
        for (require, failed) in [
            (r#"["composefs", "fs-verity"]"#, json!(["fs-verity"])),
            (r#"["commit_signature"]"#, json!(["commit_signature"])),
            (r#""uki""#, json!(["u", "k", "i"])),
            ("{ commit_signature = true }", json!(["commit_signature"])),
        ] {
            let policy = format!("[security.boot_chain]\nrequire = {require}\n");
            write(dir.path(), "etc/mios/mios.toml", policy);
            let got = measured(&dir, &probe, "composefs");
            assert_eq!((got.0.as_str(), got.1), ("fail", failed));
            if require.contains("fs-verity") {
                let host = Host::new(dir.path().to_str().unwrap()).unwrap();
                let report = build_report(&host, &probe).unwrap().0;
                assert_eq!(report["unknown_required"], json!(["fs-verity"]));
            }
        }
        // An empty `security` keeps the vendor or default requirement: the breach still fails.
        write(dir.path(), "etc/mios/mios.toml", "security = false\n");
        write(
            dir.path(),
            "proc/self/mountinfo",
            "30 1 253:0 / / rw - xfs /dev/r rw\n",
        );
        let got = measured(&dir, &probe, "composefs");
        assert_eq!((got.0.as_str(), got.1), ("fail", json!(["composefs"])));
        // A malformed vendor list is replaced by the host's.
        let vendor = "[security.boot_chain]\nrequire = 3\n";
        write(dir.path(), "usr/share/mios/mios.toml", vendor);
        let own = "[security.boot_chain]\nrequire = [\"composefs\"]\n";
        write(dir.path(), "etc/mios/mios.toml", own);
        assert_eq!(measured(&dir, &probe, "composefs").0, "fail");
        write(dir.path(), "etc/mios/mios.toml", "security = 3\n");
        let root = dir.path().to_str().unwrap().to_owned();
        let args = ["report", "--enforce", "--root", &root].map(str::to_owned);
        assert_eq!(
            main(&args),
            3,
            "a report that broke must not read as a measured breach"
        );
    }

    #[test]
    fn booted_keys_are_keys_and_not_values() {
        let signed = vardict_keys(&unhex(SIGNED)).unwrap();
        assert!(signed.contains("composefs.signed") && signed.len() == 4);
        // GLib's bytes for {'x': <'composefs.signed'>}
        let value = "7800000000000000636f6d706f736566732e7369676e6564000073021c";
        assert_eq!(
            vardict_keys(&unhex(value)).unwrap(),
            BTreeSet::from(["x".to_owned()])
        );
        assert_eq!(vardict_keys(b"composefs\0"), None);

        let (dir, probe) = fixture();
        let signed_mode = "[composefs]\nenabled = signed\nkeypath = /k\n";
        write(dir.path(), "etc/ostree/prepare-root.conf", signed_mode);
        assert!(measured(&dir, &probe, "commit_signature")
            .2
            .starts_with("fail: "));
        write(dir.path(), "run/ostree-booted", unhex(SIGNED));
        assert!(measured(&dir, &probe, "commit_signature")
            .2
            .starts_with("pass: "));
    }

    #[test]
    fn prepare_root_conf_reads_as_configparser() {
        let enabled =
            |text| ini_section(text, "composefs").map(|rows| rows.get("enabled").cloned());
        let some = |text: &str| Ok(Some(text.to_owned()));
        assert_eq!(
            enabled("[composefs] x\nENABLED: a = b\nenabled =\n  # c\n   yes\n"),
            some("\nyes")
        );
        assert_eq!(
            enabled("[DEFAULT]\nenabled=no\n[composefs]\nk=1\n"),
            some("no")
        );
        assert_eq!(enabled("[root]\nenabled=verity\n"), Ok(None));
        assert!(enabled("enabled=verity\n").is_err());
        assert!(enabled("[composefs]\nenabled=verity\njunk\n").is_err());
    }

    #[test]
    fn the_booted_uki_must_carry_the_running_command_line_and_the_configured_signature() {
        let (dir, probe) = fixture();
        let sections = [
            (".linux", "kernel"),
            (".initrd", "initrd"),
            (".cmdline", "ostree=x  rw\n\0"),
        ];
        let mut uki = vec![0u8; 0x40];
        uki[..2].copy_from_slice(b"MZ");
        uki[0x3c] = 0x40;
        uki.extend_from_slice(b"PE\0\0\0\0\x03\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
        let mut offset = 0x40 + 24 + 40 * sections.len();
        for (name, body) in sections {
            let mut entry = [0u8; 40];
            entry[..name.len()].copy_from_slice(name.as_bytes());
            for (at, value) in [(8, body.len()), (16, body.len()), (20, offset)] {
                entry[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
            }
            offset += body.len();
            uki.extend_from_slice(&entry);
        }
        uki.extend(sections.iter().flat_map(|section| section.1.bytes()));
        let root = dir.path();
        write(root, "boot/efi/EFI/Linux/mios.efi", uki);
        let vars = "sys/firmware/efi/efivars";
        write(
            root,
            &format!("{vars}/StubInfo-{EFI_LOADER}"),
            utf16("systemd-stub 257\0"),
        );
        let ident = utf16("\\EFI\\LINUX\\Mios.EFI\0");
        write(
            root,
            &format!("{vars}/StubImageIdentifier-{EFI_LOADER}"),
            ident,
        );

        let status = || measured(&dir, &probe, "uki").2;
        assert_eq!(
            status(),
            "fail: the running command line is not the one baked into the booted UKI"
        );
        write(root, "proc/cmdline", "ostree=x rw\n");
        assert!(status().ends_with("the signature was accepted by firmware only"));
        write(
            root,
            "etc/mios/mios.toml",
            "[security.boot_chain]\nuki_cert = \"/etc/c.pem\"\n",
        );
        write(root, "etc/c.pem", "");
        command_stub(root, "sbverify", "exit 0");
        assert!(status().ends_with("its signature verifies against [security.boot_chain].uki_cert"));
        command_stub(root, "sbverify", "echo refused >&2; exit 1");
        assert_eq!(status(), "fail: the booted UKI failed: uki-signature");
    }
}
