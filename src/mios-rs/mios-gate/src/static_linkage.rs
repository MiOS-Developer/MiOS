// AI-hint: Static linkage gate for mios-gate: asserts no PT_INTERP or DT_NEEDED on Linux native binaries (Law 14, ADR-0021); --census adds the SHA-256 and dependency inventory.
// AI-related: src/mios-rs/mios-gate/src/main.rs, usr/share/mios/mios.toml, automation/98-drift-checks.sh, automation/55-native-build.sh

use crate::Report;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

const CHECK: &str = "static-linkage";
const SSOT: &str = "usr/share/mios/mios.toml";
/// Where an install root holds the programs MiOS builds.
const PROGRAM_DIRS: [&str; 2] = ["usr/bin", "usr/libexec/mios"];

pub struct Options {
    pub root: PathBuf,
    pub binary: Option<PathBuf>,
    pub arch: Option<String>,
}

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// Detect ELF architecture (62 -> x86_64, 183 -> aarch64) from header.
fn detect_elf_arch(data: &[u8]) -> Option<&'static str> {
    if data.len() < 20 || data.get(..4) != Some(b"\x7fELF") {
        return None;
    }
    let machine = u16::from_le_bytes([data[18], data[19]]);
    match machine {
        62 => Some("x86_64"),
        183 => Some("aarch64"),
        _ => None,
    }
}

/// Resolve PIE requirement from SSOT or architecture defaults.
fn resolve_pie_policy(root: &Path, arch: &str) -> bool {
    let ssot_path = root.join(SSOT);
    if ssot_path.is_file() {
        if let Ok(target_policy) = mios_build::native_linux_target(root, arch) {
            return target_policy.pie;
        }
        if let Ok(content) = std::fs::read_to_string(&ssot_path) {
            if let Ok(val) = content.parse::<toml::Value>() {
                if let Some(pie_val) = val
                    .get("build")
                    .and_then(|b| b.get("native"))
                    .and_then(|n| n.get("linux"))
                    .and_then(|l| l.get("pie"))
                    .and_then(|p| p.get(arch))
                    .and_then(|v| v.as_bool())
                {
                    return pie_val;
                }
            }
        }
    }
    // Architecture default: x86_64 requires static-pie, aarch64 currently does not
    arch == "x86_64"
}

/// One approved dynamic-linkage exception ([[build.native.linux.exceptions]]): upstream binaries
/// MiOS ships but does not build, exempt only inside `scope` (relative to the image root).
#[derive(Clone, Debug)]
struct Exception {
    binaries: BTreeSet<String>,
    scope: PathBuf,
    reason: String,
    allowed_needed: BTreeMap<String, BTreeSet<String>>,
}

/// What the SSOT says the gate audits beyond MiOS's own native workspaces: the exceptions, and the
/// upstream install trees ([build.native.linux].audit_scopes) that are scanned in full whether or
/// not an exception covers them, so removing an exception makes its binaries fail instead of
/// silently leaving the scan.
#[derive(Default)]
struct Policy {
    exceptions: Vec<Exception>,
    audit_scopes: Vec<PathBuf>,
    /// Malformed SSOT entries: each is a finding, so a broken exception can never exempt anything.
    errors: Vec<String>,
}

fn relative_scope(raw: &str) -> Option<PathBuf> {
    let p = PathBuf::from(raw.trim_end_matches('/'));
    let ok = !raw.is_empty()
        && p.is_relative()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    ok.then_some(p)
}

/// Load approved dynamic linkage exceptions and audit scopes from SSOT.
fn load_policy(root: &Path) -> Policy {
    let mut policy = Policy::default();
    let text = match std::fs::read_to_string(root.join(SSOT)) {
        Ok(text) => text,
        // A bare tree of binaries carries no SSOT: no exceptions, no extra scopes.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return policy,
        Err(e) => {
            policy.errors.push(format!(
                "{SSOT} could not be read ({e}), so its linkage policy is unknown"
            ));
            return policy;
        }
    };
    let ssot = match text.parse::<toml::Value>() {
        Ok(ssot) => ssot,
        Err(_) => {
            policy.errors.push(format!(
                "{SSOT} does not parse, so its linkage policy is unknown"
            ));
            return policy;
        }
    };
    let Some(linux) = ssot
        .get("build")
        .and_then(|b| b.get("native"))
        .and_then(|n| n.get("linux"))
    else {
        return policy;
    };
    for raw in linux
        .get("audit_scopes")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
    {
        match raw.as_str().and_then(relative_scope) {
            Some(p) => policy.audit_scopes.push(p),
            None => policy.errors.push(format!(
                "[build.native.linux].audit_scopes entry {raw} is not a relative path under the image root"
            )),
        }
    }
    for (i, item) in linux
        .get("exceptions")
        .and_then(|e| e.as_array())
        .into_iter()
        .flatten()
        .enumerate()
    {
        let mut binaries: BTreeSet<String> = item
            .get("binaries")
            .and_then(|b| b.as_array())
            .into_iter()
            .flatten()
            .filter_map(|b| b.as_str().map(str::to_string))
            .collect();
        if let Some(one) = item.get("binary").and_then(|b| b.as_str()) {
            binaries.insert(one.to_string());
        }
        let scope = item
            .get("scope")
            .and_then(|s| s.as_str())
            .and_then(relative_scope);
        let reason = item
            .get("reason")
            .and_then(|r| r.as_str())
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        match scope {
            Some(scope) if !binaries.is_empty() && !reason.is_empty() => {
                if !policy.audit_scopes.contains(&scope) {
                    policy.errors.push(format!(
                        "[[build.native.linux.exceptions]] #{i} scope {} is not in [build.native.linux].audit_scopes, so nothing would audit it",
                        scope.display()
                    ));
                }
                let mut allowed_needed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
                if let Some(an_val) = item.get("allowed_needed") {
                    if let Some(table) = an_val.as_table() {
                        for (bin_name, libs_val) in table {
                            if let Some(arr) = libs_val.as_array() {
                                let libs: BTreeSet<String> = arr
                                    .iter()
                                    .filter_map(|v| v.as_str().map(str::to_string))
                                    .collect();
                                if libs.len() != arr.len() {
                                    policy.errors.push(format!(
                                        "[[build.native.linux.exceptions]] #{i} allowed_needed.{bin_name} must contain only strings"
                                    ));
                                }
                                allowed_needed.insert(bin_name.clone(), libs);
                            } else {
                                policy.errors.push(format!(
                                    "[[build.native.linux.exceptions]] #{i} allowed_needed.{bin_name} must be an array of library sonames"
                                ));
                            }
                        }
                    } else {
                        policy.errors.push(format!(
                            "[[build.native.linux.exceptions]] #{i} allowed_needed must be a table"
                        ));
                    }
                }
                policy.exceptions.push(Exception {
                    binaries,
                    scope,
                    reason,
                    allowed_needed,
                });
            }
            _ => policy.errors.push(format!(
                "[[build.native.linux.exceptions]] #{i} needs binaries, a relative scope and a reason; it exempts nothing"
            )),
        }
    }
    policy
}

/// The exception that exempts `path`: its file name is listed AND it sits inside that exception's
/// scope -- under root/<scope>, or in any tree whose path ends in <scope> (a staged artifact).
fn exemption<'a>(path: &Path, root: &Path, policy: &'a Policy) -> Option<&'a Exception> {
    let name = path.file_name()?.to_str()?;
    policy.exceptions.iter().find(|e| {
        e.binaries.contains(name)
            && (path.starts_with(root.join(&e.scope))
                || path.ancestors().skip(1).any(|a| a.ends_with(&e.scope)))
    })
}

/// What the audit records about one ELF whatever the policy says of it: the
/// interpreter it asks for and the libraries it names. The verifier stops at
/// the first PT_INTERP or DT_NEEDED; this names all of them, so a finding says
/// WHICH loader and WHICH libraries a dynamic artifact pulled in.
#[derive(Default)]
struct ElfFacts {
    arch: String,
    kind: &'static str,
    interp: Option<String>,
    needed: Vec<String>,
}

fn le(data: &[u8], offset: usize, width: usize) -> Option<u64> {
    let bytes = data.get(offset..offset.checked_add(width)?)?;
    Some(
        bytes
            .iter()
            .enumerate()
            .fold(0, |n, (i, byte)| n | ((*byte as u64) << (i * 8))),
    )
}

fn cstr(data: &[u8], offset: usize) -> Option<String> {
    let tail = data.get(offset..)?;
    let end = tail.iter().position(|b| *b == 0).unwrap_or(tail.len());
    Some(String::from_utf8_lossy(tail.get(..end)?).into_owned())
}

/// Reads a little-endian ELF64's program headers. None for anything else, or
/// for a header table that does not fit the file.
fn elf_facts(data: &[u8]) -> Option<ElfFacts> {
    if data.get(..4) != Some(b"\x7fELF") || data.get(4) != Some(&2) || data.get(5) != Some(&1) {
        return None;
    }
    let machine = le(data, 18, 2)?;
    let mut facts = ElfFacts {
        arch: match machine {
            62 => "x86_64".to_string(),
            183 => "aarch64".to_string(),
            other => format!("machine_{other}"),
        },
        kind: match le(data, 16, 2)? {
            2 => "ET_EXEC",
            3 => "ET_DYN",
            _ => "other",
        },
        ..ElfFacts::default()
    };
    let phoff = usize::try_from(le(data, 32, 8)?).ok()?;
    let phentsize = usize::try_from(le(data, 54, 2)?).ok()?;
    let phnum = usize::try_from(le(data, 56, 2)?).ok()?;
    if phentsize < 56 {
        return None;
    }
    let mut loads: Vec<(u64, u64, u64)> = Vec::new(); // (vaddr, file offset, file size)
    let mut dynamic: Option<(usize, usize)> = None;
    for index in 0..phnum {
        let base = phoff.checked_add(index.checked_mul(phentsize)?)?;
        let offset = le(data, base + 8, 8)?;
        let filesz = le(data, base + 32, 8)?;
        match le(data, base, 4)? {
            1 => loads.push((le(data, base + 16, 8)?, offset, filesz)),
            2 => dynamic = Some((usize::try_from(offset).ok()?, usize::try_from(filesz).ok()?)),
            3 => facts.interp = cstr(data, usize::try_from(offset).ok()?),
            _ => {}
        }
    }
    if let Some((start, size)) = dynamic {
        let (mut needed, mut strtab) = (Vec::new(), None);
        for entry in (start..start.saturating_add(size)).step_by(16) {
            match le(data, entry, 8) {
                None | Some(0) => break,
                Some(1) => needed.push(le(data, entry + 8, 8)?),
                Some(5) => strtab = le(data, entry + 8, 8),
                Some(_) => {}
            }
        }
        // DT_STRTAB is an address; the PT_LOAD that maps it gives its file offset.
        let strtab = strtab.and_then(|addr| {
            loads
                .iter()
                .find(|(vaddr, _, filesz)| addr >= *vaddr && addr < vaddr.saturating_add(*filesz))
                .map(|(vaddr, offset, _)| offset + (addr - vaddr))
        });
        for name in needed {
            let resolved = strtab
                .and_then(|table| usize::try_from(table.checked_add(name)?).ok())
                .and_then(|at| cstr(data, at));
            facts
                .needed
                .push(resolved.unwrap_or_else(|| format!("strtab+{name}")));
        }
    }
    Some(facts)
}

/// The verifier's reason, plus which loader and libraries the artifact names.
fn describe_failure(error: &str, data: &[u8]) -> String {
    let Some(facts) = elf_facts(data) else {
        return error.to_string();
    };
    let mut out = error.to_string();
    if let Some(interp) = &facts.interp {
        out.push_str(&format!(" [interpreter: {interp}]"));
    }
    if !facts.needed.is_empty() {
        out.push_str(&format!(" [needs: {}]", facts.needed.join(", ")));
    }
    out
}

fn check_single_binary(
    path: &Path,
    arch_override: Option<&str>,
    root: &Path,
    policy: &Policy,
    findings: &mut Vec<String>,
) -> bool {
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            findings.push(format!("{}: failed to read binary: {e}", path.display()));
            return false;
        }
    };

    if let Some(exc) = exemption(path, root, policy) {
        if !exc.allowed_needed.is_empty() {
            let Some(facts) = elf_facts(&data) else {
                findings.push(format!(
                    "{}: exempt binary is not a valid ELF64 file",
                    path.display()
                ));
                return false;
            };
            let bin_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let Some(allowed) = exc.allowed_needed.get(bin_name) else {
                findings.push(format!(
                    "{}: exempt binary '{}' missing from exception allowed_needed table",
                    path.display(),
                    bin_name
                ));
                return false;
            };
            let unapproved: Vec<&str> = facts
                .needed
                .iter()
                .map(String::as_str)
                .filter(|lib| !allowed.contains(*lib))
                .collect();
            if !unapproved.is_empty() {
                findings.push(format!(
                    "{}: exempt dynamic binary links unapproved DT_NEEDED library(ies): {} [allowed: {}]",
                    path.display(),
                    unapproved.join(", "),
                    allowed.iter().cloned().collect::<Vec<_>>().join(", ")
                ));
                return false;
            }
        }
        return true;
    }

    let arch = match arch_override {
        Some(a) => a,
        None => detect_elf_arch(&data).unwrap_or("x86_64"),
    };

    let require_pie = resolve_pie_policy(root, arch);

    if let Err(e) = mios_build::verify_static_elf(&data, arch, require_pie) {
        findings.push(format!(
            "{}: {}",
            path.display(),
            describe_failure(&e, &data)
        ));
        return false;
    }
    true
}

fn is_elf_file(path: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let mut magic = Vec::with_capacity(4);
    std::fs::File::open(path)?.take(4).read_to_end(&mut magic)?;
    Ok(magic == b"\x7fELF")
}

/// The ELF files a directory scan found, and what it could not look at: a
/// directory or file that cannot be read is a finding, never an empty result.
#[derive(Default)]
struct Scan {
    binaries: Vec<PathBuf>,
    unread: Vec<String>,
}

impl Scan {
    /// Adds the ELF files of `dir`, and of the directories below it when
    /// `recurse`. With `names`, only files so named are opened at all.
    fn collect(&mut self, dir: &Path, names: Option<&HashSet<String>>, recurse: bool) {
        self.walk(dir, names, recurse, &mut Vec::new());
    }

    /// `above` holds the real paths of the directories being walked, so a link
    /// back into one of them ends there.
    fn walk(
        &mut self,
        dir: &Path,
        names: Option<&HashSet<String>>,
        recurse: bool,
        above: &mut Vec<PathBuf>,
    ) {
        let (real, entries) = match std::fs::canonicalize(dir).and_then(|real| {
            Ok((
                real,
                std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?,
            ))
        }) {
            Ok(found) => found,
            Err(e) => {
                self.unread
                    .push(format!("{}: directory not scanned: {e}", dir.display()));
                return;
            }
        };
        if above.contains(&real) {
            return;
        }
        above.push(real);
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                if recurse {
                    self.walk(&path, names, recurse, above);
                }
                continue;
            }
            let wanted =
                names.is_none_or(|n| entry.file_name().to_str().is_some_and(|f| n.contains(f)));
            if !(wanted && path.is_file()) {
                continue;
            }
            match is_elf_file(&path) {
                Ok(true) => self.binaries.push(path),
                Ok(false) => {}
                Err(e) => self
                    .unread
                    .push(format!("{}: failed to read binary: {e}", path.display())),
            }
        }
        above.pop();
    }

    /// The directories the environment adds: each variable names one to scan,
    /// or an install root whose program directories are. One that names nothing
    /// would shrink the audit unseen.
    fn collect_overrides(&mut self, static_dir: Option<&Path>, install_root: Option<&Path>) {
        for (key, dir, subs) in [
            ("MIOS_STATIC_LINKAGE_DIR", static_dir, &[""][..]),
            ("MIOS_NATIVE_INSTALL_ROOT", install_root, &PROGRAM_DIRS[..]),
        ] {
            let Some(dir) = dir else { continue };
            if !dir.is_dir() {
                self.unread
                    .push(format!("{key} names {}, not a directory", dir.display()));
                continue;
            }
            for sub in subs {
                let p = dir.join(sub);
                if p.is_dir() {
                    self.collect(&p, None, true);
                }
            }
        }
    }
}

pub fn check(opts: &Options) -> Report {
    let policy = load_policy(&opts.root);
    let mut findings = policy.errors.clone();

    if let Some(ref binary_path) = opts.binary {
        if !binary_path.is_file() {
            return cannot_run(format!(
                "specified binary {} does not exist",
                binary_path.display()
            ));
        }

        let ok = check_single_binary(
            binary_path,
            opts.arch.as_deref(),
            &opts.root,
            &policy,
            &mut findings,
        ) && policy.errors.is_empty();

        let exception = exemption(binary_path, &opts.root, &policy);
        let summary = if ok {
            if let Some(e) = exception {
                format!(
                    "binary {} approved dynamic exception ({}) under scope {}",
                    binary_path.display(),
                    e.reason,
                    e.scope.display()
                )
            } else {
                format!(
                    "binary {} verified as static ELF (no PT_INTERP, no DT_NEEDED)",
                    binary_path.display()
                )
            }
        } else {
            format!(
                "static linkage audit failed for binary {}: {} violation(s)",
                binary_path.display(),
                findings.len()
            )
        };

        return Report {
            check: CHECK.to_string(),
            ok,
            could_not_run: None,
            summary,
            findings,
        };
    }

    let scan = scanned(opts, &policy);
    findings.extend(scan.unread);
    let binaries = scan.binaries;
    if binaries.is_empty() {
        if findings.is_empty() {
            return cannot_run(format!(
                "no standalone Linux release ELF binaries found to audit in {}",
                opts.root.display()
            ));
        }
        return Report {
            check: CHECK.to_string(),
            ok: false,
            could_not_run: None,
            summary: format!(
                "static linkage audit found no binary to read: {} finding(s)",
                findings.len()
            ),
            findings,
        };
    }

    for b in &binaries {
        check_single_binary(b, opts.arch.as_deref(), &opts.root, &policy, &mut findings);
    }

    let ok = findings.is_empty();
    let summary = if ok {
        format!(
            "{} standalone Linux release binary(ies) verified as static ELF (no PT_INTERP, no DT_NEEDED)",
            binaries.len()
        )
    } else {
        format!(
            "static linkage audit failed: {} violation(s) detected across {} binary(ies)",
            findings.len(),
            binaries.len()
        )
    };
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary,
        findings,
    }
}

fn read_toml(path: &Path) -> Result<toml::Value, String> {
    std::fs::read_to_string(path)
        .map_err(|e| e.to_string())?
        .parse()
        .map_err(|_| "it does not parse".to_string())
}

/// Executable names built by the SSOT's native workspaces ([build.native].workspaces): each member's
/// package name plus any [[bin]] names. None when they cannot be derived (no SSOT or workspace in
/// the root), in which case the directory scan keeps every ELF file. A manifest missing from a
/// workspace that is there is reported: its programs would otherwise leave the scan unseen.
fn native_binary_names(root: &Path, unread: &mut Vec<String>) -> Option<HashSet<String>> {
    let ssot = read_toml(&root.join(SSOT)).ok()?;
    let workspaces = ssot
        .get("build")?
        .get("native")?
        .get("workspaces")?
        .as_array()?;
    let mut names = HashSet::new();
    let mut absent = Vec::new();
    for ws in workspaces.iter().filter_map(|w| w.as_str()) {
        let mut manifest = |rel: String| {
            read_toml(&root.join(&rel))
                .map_err(|e| absent.push(format!("{rel}: native programs unknown: {e}")))
                .ok()
        };
        let Some(workspace) = manifest(format!("{ws}/Cargo.toml")) else {
            continue;
        };
        let members = workspace
            .get("workspace")
            .and_then(|w| w.get("members"))
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();
        for member in members.iter().filter_map(|m| m.as_str()) {
            let Some(crate_toml) = manifest(format!("{ws}/{member}/Cargo.toml")) else {
                continue;
            };
            let bins = crate_toml.get("bin").and_then(|b| b.as_array());
            names.extend(
                crate_toml
                    .get("package")
                    .into_iter()
                    .chain(bins.into_iter().flatten())
                    .filter_map(|t| t.get("name")?.as_str().map(str::to_string)),
            );
        }
    }
    if names.is_empty() {
        return None;
    }
    unread.extend(absent);
    Some(names)
}

/// The standalone Linux release ELF binaries a directory scan audits.
fn scanned(opts: &Options, policy: &Policy) -> Scan {
    let mut scan = Scan::default();
    let root = &opts.root;

    // 1. Installed FHS directories in root -- only the binaries MiOS's own native workspaces build.
    // usr/bin also holds the distribution's executables (and on a host where the repo is checked out
    // at `/`, every installed package), which this policy does not govern. On merged-/usr systems
    // `bin` is a symlink to usr/bin, so the same filter applies there and to the root itself.
    let native = native_binary_names(root, &mut scan.unread);
    for sub in PROGRAM_DIRS.iter().chain(&["bin"]) {
        let p = root.join(sub);
        if p.is_dir() {
            scan.collect(&p, native.as_ref(), true);
        }
    }
    if root.is_dir() {
        scan.collect(root, native.as_ref(), false);
    }

    // 2. Musl release target directories, and the upstream install trees named by the SSOT: in full
    // and without the native-name filter, so every ELF in a scope is either an exception inside it
    // or audited as MiOS code.
    for sub in [
        "tools/native/target/x86_64-unknown-linux-musl/release",
        "src/mios-rs/target/x86_64-unknown-linux-musl/release",
        "target/x86_64-unknown-linux-musl/release",
        "tools/native/target/aarch64-unknown-linux-musl/release",
        "src/mios-rs/target/aarch64-unknown-linux-musl/release",
        "target/aarch64-unknown-linux-musl/release",
    ]
    .iter()
    .map(Path::new)
    .chain(policy.audit_scopes.iter().map(PathBuf::as_path))
    {
        let p = root.join(sub);
        if p.is_dir() {
            scan.collect(&p, None, true);
        }
    }

    // 3. Environment overrides
    let named = |key: &str| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    scan.collect_overrides(
        named("MIOS_STATIC_LINKAGE_DIR").as_deref(),
        named("MIOS_NATIVE_INSTALL_ROOT").as_deref(),
    );

    scan.binaries.sort();
    scan.binaries.dedup();
    scan.unread.sort();
    scan.unread.dedup();
    scan
}

/// `static-linkage --census`: the gate's verdict plus an inventory of every
/// audited artifact -- SHA-256, size, architecture, ELF type, interpreter,
/// DT_NEEDED libraries, exemption and verdict -- and the dependency census
/// (library -> the binaries that need it). An OpenAI-format structured object
/// whose exit code is the gate's own, so a census is never a softer gate.
pub fn census(opts: &Options) -> (String, u8) {
    use sha2::Digest;

    let report = check(opts);
    let policy = load_policy(&opts.root);
    let targets = match &opts.binary {
        Some(b) if b.is_file() => vec![b.clone()],
        Some(_) => Vec::new(),
        None => scanned(opts, &policy).binaries,
    };
    let mut dependencies: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut binaries = Vec::new();
    for path in &targets {
        let data = std::fs::read(path).unwrap_or_default();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let facts = elf_facts(&data).unwrap_or_default();
        let exception = exemption(path, &opts.root, &policy);
        let exempt = exception.is_some();
        let mut reasons = Vec::new();
        let passed = check_single_binary(
            path,
            opts.arch.as_deref(),
            &opts.root,
            &policy,
            &mut reasons,
        );
        for lib in &facts.needed {
            dependencies
                .entry(lib.clone())
                .or_default()
                .insert(name.clone());
        }
        let verdict = if exempt && passed {
            "exempt".to_string()
        } else if passed {
            "static".to_string()
        } else {
            reasons.join("; ")
        };
        binaries.push(serde_json::json!({
            "path": path.display().to_string(),
            "sha256": format!("{:x}", sha2::Sha256::digest(&data)),
            "size": data.len(),
            "arch": facts.arch,
            "type": facts.kind,
            "interpreter": facts.interp,
            "needed": facts.needed,
            "exempt": exempt,
            "exempt_scope": exception.map(|e| e.scope.display().to_string()),
            "exempt_reason": exception.map(|e| e.reason.clone()),
            "verdict": verdict,
        }));
    }
    let status = if report.could_not_run.is_some() {
        "could_not_run"
    } else if report.ok {
        "clean"
    } else {
        "violations"
    };
    let value = serde_json::json!({
        "check": CHECK,
        "status": status,
        "summary": report.could_not_run.clone().unwrap_or_else(|| report.summary.clone()),
        "findings": report.findings,
        "census": { "binaries": binaries, "dependencies": dependencies },
    });
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| {
        // Serialising our own object cannot fail, but a gate never panics.
        format!(
            "{{\"check\":\"{CHECK}\",\"status\":\"could_not_run\",\
             \"summary\":\"census could not be serialised\",\"findings\":[]}}"
        )
    });
    (text, report.code())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn make_elf(extra: u32) -> Vec<u8> {
        let mut data = vec![0_u8; 256];
        data[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        let mut put = |at: usize, value: u64, width: usize| {
            data[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
        };
        put(16, 2, 2); // ET_EXEC
        put(18, 62, 2); // x86_64
        put(20, 1, 4);
        put(24, 0x1080, 8); // entry
        put(32, 64, 8); // phoff
        put(52, 64, 2); // ehsize
        put(54, 56, 2); // phentsize
        put(56, 2, 2); // phnum
        put(64, 1, 4); // PT_LOAD
        put(68, 5, 4); // PF_R | PF_X
        put(80, 0x1000, 8); // vaddr
        put(96, 256, 8); // filesz
        put(104, 256, 8); // memsz
        put(120, extra as u64, 4);
        if extra == 2 {
            put(128, 224, 8); // PT_DYNAMIC offset
            put(152, 32, 8); // filesz
        }
        data
    }

    fn patched(mut elf: Vec<u8>, edits: &[(usize, &[u8])]) -> Vec<u8> {
        for (at, bytes) in edits {
            elf[*at..at + bytes.len()].copy_from_slice(bytes);
        }
        elf
    }

    fn static_pie() -> Vec<u8> {
        patched(
            make_elf(2),
            &[
                (16, &3_u16.to_le_bytes()),            // ET_DYN
                (224, &0x6fff_fffb_u64.to_le_bytes()), // DT_FLAGS_1
                (232, &0x0800_0001_u64.to_le_bytes()), // DF_1_PIE
            ],
        )
    }

    /// Needs a library whose name no DT_STRTAB resolves.
    fn needs_unnamed() -> Vec<u8> {
        patched(make_elf(2), &[(224, &1_u64.to_le_bytes())])
    }

    fn needs_libfoo() -> Vec<u8> {
        patched(
            make_elf(2),
            &[
                (224, &5_u64.to_le_bytes()),              // DT_STRTAB
                (232, &(0x1000_u64 + 200).to_le_bytes()), // -> file offset 200
                (240, &1_u64.to_le_bytes()),              // DT_NEEDED
                (248, &1_u64.to_le_bytes()),              // strtab + 1
                (201, b"libfoo.so"),
            ],
        )
    }

    fn interp() -> Vec<u8> {
        patched(
            make_elf(3),
            &[
                (128, &200_u64.to_le_bytes()), // p_offset
                (152, &18_u64.to_le_bytes()),  // p_filesz
                (200, b"/lib/ld-musl.so.1"),
            ],
        )
    }

    const INTERP: &str =
        "static policy rejects ELF interpreter (PT_INTERP) [interpreter: /lib/ld-musl.so.1]";
    const LIBFOO: &str = "static policy rejects dynamic dependency (DT_NEEDED) [needs: libfoo.so]";
    const NOT_ELF64: &str = "expected a complete little-endian ELF64 executable";
    const NEEDS_PIE: &str =
        "[build.native.linux].pie requires a static-pie executable (ET_DYN with DF_1_PIE)";
    const PORTAL: &str = "usr/lib/mios/portal";
    const SCOPES: &str = "[build.native.linux]\naudit_scopes = [\"usr/lib/mios/portal\"]\n";
    const GECKO: &str = "[[build.native.linux.exceptions]]\nscope = \"usr/lib/mios/portal\"\nreason = \"upstream Gecko\"\nbinaries = [\"mios-portal\", \"libxul.so\", \"plugin-container\", \"libclearkey.so\"]\n";
    const NATIVE: &str = "[build.native]\nworkspaces = [\"ws\"]\n";
    const NO_REASON: &str = "[[build.native.linux.exceptions]] #0 needs binaries, a relative scope and a reason; it exempts nothing";

    type Files = Vec<(String, Vec<u8>)>;

    fn files(list: &[(&str, Vec<u8>)]) -> Files {
        list.iter()
            .map(|(p, b)| (p.to_string(), b.clone()))
            .collect()
    }

    /// The portal tree: four dynamic upstream binaries, plus `more`.
    fn portal(more: &[(&str, Vec<u8>)]) -> Files {
        let mut out = files(more);
        for name in ["mios-portal", "libxul.so", "plugin-container"] {
            out.push((format!("{PORTAL}/{name}"), needs_libfoo()));
        }
        let nested = format!("{PORTAL}/gmp-clearkey/0.1/libclearkey.so");
        out.push((nested, needs_unnamed()));
        out
    }

    fn allowed(portal_lib: &str) -> String {
        format!("{SCOPES}{GECKO}[build.native.linux.exceptions.allowed_needed]\n\"mios-portal\" = [\"{portal_lib}\"]\n\"libxul.so\" = [\"libfoo.so\"]\n\"plugin-container\" = [\"libfoo.so\"]\n\"libclearkey.so\" = [\"strtab+0\"]\n")
    }

    struct Case {
        name: &'static str,
        files: Files,
        ssot: String,
        /// Audit this one file instead of scanning the tree.
        binary: Option<&'static str>,
        arch: Option<&'static str>,
        /// What the summary (or the could-not-run reason) says.
        says: &'static str,
        code: u8,
        findings: Vec<String>,
    }

    fn case(
        name: &'static str,
        files: Files,
        ssot: &str,
        binary: Option<&'static str>,
        says: &'static str,
        findings: &[&str],
    ) -> Case {
        Case {
            name,
            files,
            ssot: ssot.to_string(),
            binary,
            arch: Some("x86_64"),
            says,
            code: u8::from(!findings.is_empty()),
            findings: findings.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn tree(files: &Files, ssot: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let mut all = files.clone();
        if !ssot.is_empty() {
            all.push((SSOT.to_string(), ssot.into()));
        }
        for (path, bytes) in all {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        tmp
    }

    /// Every way a tree or one artifact passes, fails or cannot be audited. The
    /// census of the same subject must reach the same exit code: it is never a
    /// softer gate.
    #[test]
    fn linkage_audit() {
        const ONE: &str = "1 standalone Linux release binary(ies) verified as static ELF (no PT_INTERP, no DT_NEEDED)";
        const FAILED: &str = "static linkage audit failed";
        let bad = |name: &str, why: &str| format!("{name}: {why}");
        // One artifact given by --binary: (case, bytes, reason; empty = static).
        let singles: [(&str, Vec<u8>, &str); 12] = [
            ("one static-pie", static_pie(), ""),
            ("a loader is named", interp(), INTERP),
            (
                "a loader whose name cannot be read",
                patched(make_elf(3), &[(128, &999_999_u64.to_le_bytes())]),
                "static policy rejects ELF interpreter (PT_INTERP)",
            ),
            ("a library is named", needs_libfoo(), LIBFOO),
            (
                "a library without a string table",
                needs_unnamed(),
                "static policy rejects dynamic dependency (DT_NEEDED) [needs: strtab+0]",
            ),
            ("not position independent", make_elf(0), NEEDS_PIE),
            (
                "not an ELF",
                b"MZ\x90\x00not_an_elf_binary".to_vec(),
                NOT_ELF64,
            ),
            ("an empty file", Vec::new(), NOT_ELF64),
            ("a truncated header", static_pie()[..24].to_vec(), NOT_ELF64),
            (
                "corrupt magic",
                patched(static_pie(), &[(0, b"\x7fBAD")]),
                NOT_ELF64,
            ),
            (
                "program headers past the end",
                patched(static_pie(), &[(32, &999_999_u64.to_le_bytes())]),
                "truncated ELF program header",
            ),
            (
                "another architecture",
                patched(static_pie(), &[(18, &183_u16.to_le_bytes())]),
                "ELF architecture or executable type does not match selected target",
            ),
        ];
        let mut cases: Vec<Case> = singles
            .into_iter()
            .map(|(name, bytes, why)| {
                let (says, found) = match why {
                    "" => (
                        "verified as static ELF (no PT_INTERP, no DT_NEEDED)",
                        vec![],
                    ),
                    _ => (
                        "audit failed for binary ROOT/tool: 1 violation(s)",
                        vec![bad("ROOT/tool", why)],
                    ),
                };
                let found: Vec<&str> = found.iter().map(String::as_str).collect();
                case(
                    name,
                    files(&[("tool", bytes)]),
                    "",
                    Some("tool"),
                    says,
                    &found,
                )
            })
            .collect();

        let aarch64 = patched(make_elf(0), &[(18, &183_u16.to_le_bytes())]);
        let pie = |name: &str| (name.to_string(), static_pie());
        let deep = "usr/bin/sub_level_00/sub_level_01/sub_level_02/sub_level_03/sub_level_04/sub_level_05/sub_level_06/sub_level_07/sub_level_08/sub_level_09/deep_service";
        let workspace = |more: &[(&str, Vec<u8>)]| {
            let mut out = files(more);
            out.push((
                "ws/Cargo.toml".into(),
                b"[workspace]\nmembers = [\"tool\"]\n".to_vec(),
            ));
            out
        };
        let member = b"[package]\nname = \"mios-tool\"\n[[bin]]\nname = \"mios-extra\"\n".to_vec();
        cases.extend([
            case("a flat tree", files(&[("my_service", static_pie())]), "", None, ONE, &[]),
            case("a deeply nested program", files(&[(deep, static_pie())]), "", None, ONE, &[]),
            case("a program under libexec", files(&[("usr/libexec/mios/nested", static_pie())]), "", None, ONE, &[]),
            case(
                "every program of a staged image",
                ["miosd", "mios-gate", "mios-probe", "mios-toml-get", "mios-agent-relay"]
                    .map(|b| pie(&format!("usr/bin/{b}")))
                    .to_vec(),
                "",
                None,
                "5 standalone Linux release binary(ies) verified",
                &[],
            ),
            case(
                "one dynamic program beside a static one",
                files(&[("dynamic_service", interp()), ("good_service", static_pie())]),
                "",
                None,
                "static linkage audit failed: 1 violation(s) detected across 2 binary(ies)",
                &[&bad("ROOT/dynamic_service", INTERP)],
            ),
            case(
                "every defect is reported",
                files(&[("bad1", interp()), ("bad2", needs_libfoo()), ("bad3", b"\x7fELF\0\0\0\0\0\0\0\0\0\0".to_vec())]),
                "",
                None,
                "3 violation(s) detected across 3 binary(ies)",
                &[&bad("ROOT/bad1", INTERP), &bad("ROOT/bad2", LIBFOO), &bad("ROOT/bad3", NOT_ELF64)],
            ),
            Case {
                arch: None,
                ..case("the header names the architecture", files(&[("arm", aarch64.clone()), ("x86", static_pie())]), "", None, "2 standalone", &[])
            },
            Case {
                arch: None,
                ..case(
                    "the SSOT decides position independence",
                    files(&[("arm", aarch64)]),
                    "[build.native.linux.pie]\naarch64 = true\n",
                    None,
                    FAILED,
                    &[&bad("ROOT/arm", NEEDS_PIE)],
                )
            },
            Case {
                code: 2,
                ..case("no such binary", files(&[]), "", Some("absent"), "specified binary ROOT/absent does not exist", &[])
            },
            Case {
                code: 2,
                ..case("nothing to audit", files(&[]), "", None, "no standalone Linux release ELF binaries found to audit in ROOT", &[])
            },
            case(
                "an SSOT that does not parse",
                files(&[("my_service", static_pie())]),
                "[build",
                None,
                FAILED,
                &["usr/share/mios/mios.toml does not parse, so its linkage policy is unknown"],
            ),
            case(
                "an SSOT that cannot be read",
                files(&[("usr/share/mios/mios.toml/x", Vec::new())]),
                "",
                None,
                "found no binary to read: 1 finding(s)",
                &["usr/share/mios/mios.toml could not be read (Is a directory (os error 21)), so its linkage policy is unknown"],
            ),
            case(
                "programs MiOS does not build are left alone",
                workspace(&[
                    ("ws/tool/Cargo.toml", member.clone()),
                    ("usr/bin/mios-tool", static_pie()),
                    ("usr/bin/mios-extra", static_pie()),
                    ("usr/bin/distribution", interp()),
                ]),
                NATIVE,
                None,
                "2 standalone Linux release binary(ies) verified",
                &[],
            ),
            case(
                "a second program of a crate is audited",
                workspace(&[("ws/tool/Cargo.toml", member.clone()), ("usr/bin/mios-extra", interp())]),
                NATIVE,
                None,
                FAILED,
                &[&bad("ROOT/usr/bin/mios-extra", INTERP)],
            ),
            case(
                "a crate whose manifest is gone",
                files(&[
                    ("ws/Cargo.toml", b"[workspace]\nmembers = [\"tool\", \"gone\"]\n".to_vec()),
                    ("ws/tool/Cargo.toml", member),
                    ("usr/bin/mios-tool", static_pie()),
                    ("usr/bin/gone", interp()),
                ]),
                NATIVE,
                None,
                FAILED,
                &["ws/gone/Cargo.toml: native programs unknown: No such file or directory (os error 2)"],
            ),
            case("listed upstream binaries in scope", portal(&[]), &format!("{SCOPES}{GECKO}"), None, "4 standalone", &[]),
            case(
                "an unlisted library in scope",
                portal(&[("usr/lib/mios/portal/libsneaky.so", needs_libfoo())]),
                &format!("{SCOPES}{GECKO}"),
                None,
                FAILED,
                &[&bad("ROOT/usr/lib/mios/portal/libsneaky.so", LIBFOO)],
            ),
            case(
                "the exception removed",
                portal(&[]),
                SCOPES,
                None,
                "4 violation(s) detected across 4 binary(ies)",
                &[
                    "ROOT/usr/lib/mios/portal/gmp-clearkey/0.1/libclearkey.so: static policy rejects dynamic dependency (DT_NEEDED) [needs: strtab+0]",
                    &bad("ROOT/usr/lib/mios/portal/libxul.so", LIBFOO),
                    &bad("ROOT/usr/lib/mios/portal/mios-portal", LIBFOO),
                    &bad("ROOT/usr/lib/mios/portal/plugin-container", LIBFOO),
                ],
            ),
            case(
                "a listed name outside its scope",
                portal(&[("libxul.so", needs_libfoo())]),
                &format!("{SCOPES}{GECKO}"),
                Some("libxul.so"),
                FAILED,
                &[&bad("ROOT/libxul.so", LIBFOO)],
            ),
            case(
                "a listed name in a staged copy of its scope",
                portal(&[("stage/usr/lib/mios/portal/libxul.so", needs_libfoo())]),
                &format!("{SCOPES}{GECKO}"),
                Some("stage/usr/lib/mios/portal/libxul.so"),
                "approved dynamic exception (upstream Gecko) under scope usr/lib/mios/portal",
                &[],
            ),
            case(
                "one listed binary",
                portal(&[]),
                &format!("{SCOPES}{GECKO}"),
                Some("usr/lib/mios/portal/mios-portal"),
                "approved dynamic exception (upstream Gecko) under scope usr/lib/mios/portal",
                &[],
            ),
            case(
                "an exception without a reason",
                files(&[("my_service", static_pie())]),
                &format!("{SCOPES}{}", GECKO.replace("reason = \"upstream Gecko\"\n", "")),
                None,
                FAILED,
                &[NO_REASON],
            ),
            case(
                "an exception without a reason exempts nothing",
                files(&[("usr/lib/mios/portal/libxul.so", needs_libfoo())]),
                &format!("{SCOPES}{}", GECKO.replace("reason = \"upstream Gecko\"\n", "")),
                None,
                FAILED,
                &[NO_REASON, &bad("ROOT/usr/lib/mios/portal/libxul.so", LIBFOO)],
            ),
            case(
                "an exception with an absolute scope",
                files(&[]),
                &format!("{SCOPES}{}", GECKO.replace(PORTAL, "/abs/portal")),
                None,
                "found no binary to read: 1 finding(s)",
                &[NO_REASON],
            ),
            case("only allowed libraries", portal(&[]), &allowed("libfoo.so"), None, "4 standalone", &[]),
            case(
                "a library that is not allowed",
                portal(&[]),
                &allowed("libc.so.6"),
                None,
                FAILED,
                &["ROOT/usr/lib/mios/portal/mios-portal: exempt dynamic binary links unapproved DT_NEEDED library(ies): libfoo.so [allowed: libc.so.6]"],
            ),
            case(
                "an allowed list that leaves a binary out",
                portal(&[]),
                &allowed("libfoo.so").replace("\"libxul.so\" = [\"libfoo.so\"]\n", ""),
                None,
                FAILED,
                &["ROOT/usr/lib/mios/portal/libxul.so: exempt binary 'libxul.so' missing from exception allowed_needed table"],
            ),
            case(
                "a listed binary that is not an ELF",
                files(&[("usr/lib/mios/portal/libxul.so", b"MZ".to_vec())]),
                &allowed("libfoo.so"),
                Some("usr/lib/mios/portal/libxul.so"),
                FAILED,
                &["ROOT/usr/lib/mios/portal/libxul.so: exempt binary is not a valid ELF64 file"],
            ),
        ]);

        let mut failed = Vec::new();
        for c in &cases {
            let tmp = tree(&c.files, &c.ssot);
            let root = tmp.path();
            let opts = Options {
                root: root.to_path_buf(),
                binary: c.binary.map(|b| root.join(b)),
                arch: c.arch.map(str::to_string),
            };
            let report = check(&opts);
            let plain = |s: &str| s.replace(root.to_str().unwrap(), "ROOT");
            let findings: Vec<String> = report.findings.iter().map(|f| plain(f)).collect();
            let said = plain(report.could_not_run.as_deref().unwrap_or(&report.summary));
            let codes = (report.code(), census(&opts).1);
            if codes != (c.code, c.code)
                || findings != c.findings
                || !said.contains(c.says)
                || (c.code == 1 && said.contains("verified as static ELF"))
            {
                failed.push(format!("{}: {codes:?} {said:?} {findings:#?}", c.name));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// The census inventory, what a scan reports it could not read, and the
    /// exceptions the shipped SSOT really declares.
    #[test]
    fn census_scan_and_shipped_policy() {
        use sha2::Digest;
        let census_of = |tmp: &tempfile::TempDir| -> serde_json::Value {
            let (text, _) = census(&Options {
                root: tmp.path().to_path_buf(),
                binary: None,
                arch: Some("x86_64".into()),
            });
            serde_json::from_str(&text).unwrap()
        };
        let (good, bad) = (static_pie(), needs_libfoo());
        let mixed = census_of(&tree(
            &files(&[("good_bin", good.clone()), ("dyn_bin", bad)]),
            "",
        ));
        let gecko = census_of(&tree(&portal(&[]), &format!("{SCOPES}{GECKO}")));
        let empty = census_of(&tree(&files(&[]), ""));
        let bins = |v: &serde_json::Value| v["census"]["binaries"].as_array().unwrap().clone();

        let tmp = tempfile::tempdir().unwrap();
        let at = |sub: &str| tmp.path().join(sub);
        std::fs::create_dir_all(at("usr/bin")).unwrap();
        std::fs::write(at("usr/bin/tool"), static_pie()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(".", at("usr/bin/loop")).unwrap();
        let mut absent = Scan::default();
        absent.collect(&at("absent"), None, true);
        absent.collect_overrides(Some(&at("absent")), Some(&at("absent")));
        let mut named = Scan::default();
        named.collect_overrides(Some(&at("usr")), Some(tmp.path()));

        let shipped = load_policy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."));
        let exception = shipped
            .exceptions
            .iter()
            .find(|e| e.binaries.contains("libxul.so"));

        let rows = [
            (
                "a mixed tree is a violation",
                mixed["status"] == "violations",
            ),
            ("both binaries are listed", bins(&mixed).len() == 2),
            ("the dynamic one names its library", {
                let b = &bins(&mixed)[0];
                b["path"].as_str().unwrap().ends_with("dyn_bin")
                    && b["needed"] == serde_json::json!(["libfoo.so"])
                    && b["interpreter"].is_null()
                    && b["verdict"].as_str().unwrap().contains("DT_NEEDED")
            }),
            ("the static one is inventoried", {
                let b = &bins(&mixed)[1];
                b["path"].as_str().unwrap().ends_with("good_bin")
                    && b["verdict"] == "static"
                    && b["sha256"] == format!("{:x}", sha2::Sha256::digest(&good))
                    && b["size"] == good.len()
                    && b["arch"] == "x86_64"
                    && b["type"] == "ET_DYN"
                    && b["needed"] == serde_json::json!([])
            }),
            (
                "libraries name who needs them",
                mixed["census"]["dependencies"] == serde_json::json!({"libfoo.so": ["dyn_bin"]}),
            ),
            (
                "listed upstream binaries are exempt with scope and reason",
                gecko["status"] == "clean"
                    && bins(&gecko).len() == 4
                    && bins(&gecko).iter().all(|b| {
                        b["exempt"] == true
                            && b["verdict"] == "exempt"
                            && b["exempt_scope"] == PORTAL
                            && b["exempt_reason"] == "upstream Gecko"
                    }),
            ),
            (
                "nothing to list could not run",
                empty["status"] == "could_not_run",
            ),
            (
                "a directory that is not there is reported",
                absent.binaries.is_empty()
                    && absent.unread.len() == 3
                    && absent.unread[0].contains("directory not scanned")
                    && absent.unread[1].starts_with("MIOS_STATIC_LINKAGE_DIR names ")
                    && absent.unread[2].starts_with("MIOS_NATIVE_INSTALL_ROOT names "),
            ),
            (
                "both named directories are scanned, and a link to itself ends",
                named.binaries == [at("usr/bin/tool"), at("usr/bin/tool")]
                    && named.unread.is_empty(),
            ),
            (
                "the shipped policy is well formed",
                shipped.errors.is_empty(),
            ),
            (
                "the shipped exception covers what the browser artifact ships",
                exception.is_some_and(|e| {
                    [
                        "mios-portal",
                        "firefox-bin",
                        "pingsender",
                        "plugin-container",
                    ]
                    .iter()
                    .all(|n| e.binaries.contains(*n))
                }),
            ),
            (
                "and only inside the audited portal directory, with its reason",
                exception.is_some_and(|e| {
                    e.scope == Path::new(PORTAL)
                        && e.reason.len() > 20
                        && shipped.audit_scopes.contains(&e.scope)
                }),
            ),
        ];
        let failed: Vec<&str> = rows.iter().filter(|r| !r.1).map(|r| r.0).collect();
        assert!(
            failed.is_empty(),
            "{failed:?}\n{mixed:#}\n{gecko:#}\n{empty:#}\n{:?}\n{:?}\n{:?}",
            absent.unread,
            named.binaries,
            shipped.errors
        );
    }
}
