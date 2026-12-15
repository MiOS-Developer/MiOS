// AI-hint: `mios-gen wsl-kernel plan|build|install|load|loadable|ready|status|remove` -- the virtual KMS device (vkms) a WSL guest (MiOS-DEV) needs for the MiOS (Hyprland) desktop ([wsl2].kms, [wsl2.kernel]). build fetches the Microsoft WSL2-Linux-Kernel tag (mode "modules": the running kernel's own tag, /proc/config.gz and toolchain, refusing any built-in change and checking modversions against the stock modules; mode "kernel": the LATEST tag with Microsoft/config-wsl, a bzImage and a modules VHD) and builds it in a no-network builder container under the build lock; install stages it root-owned under store_dir; load (mios-wsl-kms.service) insmods it and names the card with a runtime udev alias; ready gates the operator's headless desktop unit; status / remove report and revert.
// AI-related: usr/share/mios/mios.toml [wsl2] [wsl2.kernel] [units."mios-wsl-kms.service"] [user_units."mios-wsl-desktop.service"], tools/native/mios-service-core/src/wsl_kms.rs, tools/native/mios-service-core/src/remote_avail.rs, build-mios.ps1 (Set-MiosWslKernel), usr/share/doc/mios/wsl-kms.md
// AI-functions: run, plan, build, install, load, loadable, ready, remove, elf_section, modinfo, versions, symvers, parse_config, merge_config, config_delta, module_refusals, closure, abi_check, containerfile, udev_rule, BuildLock
//! Never touches a live session: build runs as the operator in a rootless, network-less container;
//! install/load/remove are explicit root commands; no WSL restart and no Windows file is written here
//! (mode "kernel" stages its bzImage + modules VHD for the Windows-side install, which needs the
//! operator's OK because it restarts every WSL distro).

use mios_service_core::wsl_kms::{
    self, version_of, AbiCheck, Config, Fragment, LoadResult, Manifest, Mode, ModuleEntry,
    LOAD_RESULT, MANIFEST,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml::Value;

/// A build that found the build lock held exits with EX_TEMPFAIL, as `flock -n -E 75` does.
#[cfg_attr(not(unix), allow(dead_code))]
pub const LOCK_BUSY: i32 = 75;

pub struct Opts {
    pub mode: Option<String>,
    pub wait: bool,
    pub jobs: Option<u32>,
    pub work_dir: Option<PathBuf>,
    pub release: Option<String>,
    pub remote: bool,
    pub dry_run: bool,
    pub sys: PathBuf,
    pub proc_: PathBuf,
}

type Res<T> = Result<T, (String, i32)>;

fn e1<T>(r: Result<T, String>) -> Res<T> {
    r.map_err(|e| (e, 1))
}

// ------------------------------------------------------------------ ELF / modinfo / modversions

/// The bytes of section `want` of a little-endian ELF64 file (a .ko).
pub fn elf_section<'a>(elf: &'a [u8], want: &str) -> Option<&'a [u8]> {
    if elf.len() < 64 || &elf[..4] != b"\x7fELF" || elf[4] != 2 || elf[5] != 1 {
        return None;
    }
    let u16_at = |o: usize| {
        elf.get(o..o.checked_add(2)?)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
    };
    let u32_at = |o: usize| {
        elf.get(o..o.checked_add(4)?)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let u64_at = |o: usize| {
        elf.get(o..o.checked_add(8)?).and_then(|b| {
            usize::try_from(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))
            .ok()
        })
    };
    let (shoff, shentsize, shnum, shstrndx) =
        (u64_at(0x28)?, u16_at(0x3a)?, u16_at(0x3c)?, u16_at(0x3e)?);
    if shentsize < 64 || shstrndx >= shnum {
        return None;
    }
    let sh = |i: usize| -> Option<(usize, usize, usize)> {
        let b = shoff.checked_add(i.checked_mul(shentsize)?)?;
        Some((
            u32_at(b)?,
            u64_at(b.checked_add(24)?)?,
            u64_at(b.checked_add(32)?)?,
        ))
    };
    let (_, str_off, str_size) = sh(shstrndx)?;
    let strtab = elf.get(str_off..str_off.checked_add(str_size)?)?;
    for i in 0..shnum {
        let (name, off, size) = sh(i)?;
        let n = strtab.get(name..)?;
        let end = n.iter().position(|c| *c == 0)?;
        if &n[..end] == want.as_bytes() {
            return elf.get(off..off.checked_add(size)?);
        }
    }
    None
}

/// .modinfo key=value strings (name, vermagic, depends, ...; the last value of a repeated key).
pub fn modinfo(elf: &[u8]) -> BTreeMap<String, String> {
    elf_section(elf, ".modinfo")
        .map(|s| {
            s.split(|c| *c == 0)
                .filter_map(|kv| {
                    let kv = std::str::from_utf8(kv).ok()?;
                    let (k, v) = kv.split_once('=')?;
                    Some((k.to_owned(), v.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// __versions: (symbol, CRC) the module was linked against (struct modversion_info: an unsigned
/// long CRC and a 56-byte name on x86_64).
pub fn versions(elf: &[u8]) -> Vec<(String, u32)> {
    let Some(s) = elf_section(elf, "__versions") else {
        return Vec::new();
    };
    s.as_chunks::<64>()
        .0
        .iter()
        .filter_map(|e| {
            let crc = u32::from_le_bytes([e[0], e[1], e[2], e[3]]);
            let name = &e[8..];
            let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
            let name = std::str::from_utf8(&name[..end]).ok()?;
            (!name.is_empty()).then(|| (name.to_owned(), crc))
        })
        .collect()
}

/// Module.symvers: symbol -> (CRC, exporting module; "vmlinux" for the kernel image).
pub fn symvers(text: &str) -> BTreeMap<String, (u32, String)> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let crc = u32::from_str_radix(f.first()?.trim_start_matches("0x"), 16).ok()?;
            Some(((*f.get(1)?).to_owned(), (crc, (*f.get(2)?).to_owned())))
        })
        .collect()
}

/// The module name a file carries in /sys/module ("drm-kms-helper.ko" -> "drm_kms_helper").
fn module_name_of(file: &Path) -> Option<String> {
    let stem = file.file_name()?.to_str()?.strip_suffix(".ko")?;
    Some(stem.replace('-', "_"))
}

// ------------------------------------------------------------------ Kconfig

/// .config symbols: "CONFIG_X" -> "y" | "m" | "n" (is not set) | value.
pub fn parse_config(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix("# ") {
            if let Some(sym) = rest.strip_suffix(" is not set") {
                if sym.starts_with("CONFIG_") {
                    out.insert(sym.to_owned(), "n".to_owned());
                }
            }
        } else if let Some((k, v)) = l.split_once('=') {
            if k.starts_with("CONFIG_") {
                out.insert(k.to_owned(), v.to_owned());
            }
        }
    }
    out
}

/// `base` with every fragment symbol's line replaced by the fragment's (appended at the end).
pub fn merge_config(base: &str, fragments: &[Fragment]) -> String {
    let syms: BTreeSet<&str> = fragments.iter().map(|f| f.symbol.as_str()).collect();
    let mut out: Vec<String> = base
        .lines()
        .filter(|l| {
            let sym = l
                .strip_prefix("# ")
                .and_then(|r| r.strip_suffix(" is not set"))
                .or_else(|| l.split_once('=').map(|(k, _)| k));
            !sym.is_some_and(|s| syms.contains(s))
        })
        .map(str::to_owned)
        .collect();
    out.push("# MiOS [wsl2.kernel] fragment".into());
    out.extend(fragments.iter().map(Fragment::line));
    out.join("\n") + "\n"
}

/// Every difference between two configs, "CONFIG_X: old -> new" ("-" = absent).
pub fn config_delta(
    base: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
) -> Vec<String> {
    let keys: BTreeSet<&String> = base.keys().chain(new.keys()).collect();
    keys.into_iter()
        .filter_map(|k| {
            let (a, b) = (base.get(k), new.get(k));
            let unset = |v: Option<&String>| v.is_none_or(|v| v == "n");
            if a == b || (unset(a) && unset(b)) {
                return None;
            }
            Some(format!(
                "{k}: {} -> {}",
                a.map_or("-", String::as_str),
                b.map_or("-", String::as_str)
            ))
        })
        .collect()
}

/// A module build loads into the running kernel: of the delta, everything that is not an unset
/// option becoming a module (or an option the base never had) would change the built-in kernel
/// the modules link against, and is refused.
pub fn module_refusals(
    base: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
) -> Vec<String> {
    config_delta(base, new)
        .into_iter()
        .filter(|line| {
            let sym = line.split(':').next().unwrap_or_default();
            let (a, b) = (base.get(sym), new.get(sym));
            !matches!(
                (a.map(String::as_str), b.map(String::as_str)),
                (None, _) | (Some("n"), Some("m"))
            )
        })
        .collect()
}

// ------------------------------------------------------------------ builder

/// The builder image's Containerfile: the SSOT toolchain on the SSOT base image.
pub fn containerfile(cfg: &Config) -> String {
    let clean = if cfg.builder_clean.trim().is_empty() {
        String::new()
    } else {
        format!(" && {}", cfg.builder_clean.trim())
    };
    format!(
        "# Rendered by mios-gen wsl-kernel from /usr/share/mios/mios.toml [wsl2.kernel] -- do not edit.\n\
         FROM {}\n\
         RUN {} {}{clean}\n",
        cfg.builder_image,
        cfg.builder_install.trim(),
        cfg.builder_packages.join(" ")
    )
}

/// The local image tag: the Containerfile's content hash, so an SSOT change builds a new image.
pub fn builder_tag(cfg: &Config) -> String {
    let h = hex(&Sha256::digest(containerfile(cfg).as_bytes()));
    format!("localhost/mios-wsl-kernel-builder:{}", &h[..12])
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha256_file(p: &Path) -> Result<String, String> {
    let mut f = fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", p.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

fn run_cmd(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd.output().map_err(|e| format!("{what}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = err.lines().rev().take(12).collect();
        return Err(format!(
            "{what} failed ({}): {}",
            out.status,
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A command run in the builder container: no network, the work tree mounted at its own path.
fn in_builder(
    image: &str,
    work: &Path,
    cwd: &Path,
    args: &[String],
    what: &str,
) -> Result<String, String> {
    let mut c = Command::new("podman");
    c.args([
        "run",
        "--rm",
        "--network=none",
        "--security-opt=label=disable",
        "-v",
    ])
    .arg(format!("{0}:{0}", work.display()))
    .arg("-w")
    .arg(cwd)
    .arg(image)
    .args(args);
    eprintln!("[wsl-kernel] {what}: {}", args.join(" "));
    run_cmd(&mut c, what)
}

/// The build lock (`flock` on [wsl2.kernel].build_lock, "~/" = $HOME): held for the heavy phase.
pub struct BuildLock {
    _file: fs::File,
}

impl BuildLock {
    pub fn path(cfg: &Config) -> Result<PathBuf, String> {
        match cfg.build_lock.strip_prefix("~/") {
            Some(rest) => std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(rest))
                .ok_or_else(|| "HOME is unset: cannot place the ~/ build lock".to_string()),
            None => Ok(PathBuf::from(&cfg.build_lock)),
        }
    }

    #[cfg(unix)]
    pub fn acquire(cfg: &Config, wait: bool) -> Res<Self> {
        use rustix::fs::{flock, FlockOperation};
        let p = e1(Self::path(cfg))?;
        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .map_err(|e| (format!("{}: {e}", p.display()), 1))?;
        loop {
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return Ok(Self { _file: file }),
                Err(e) if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::AGAIN => {
                    if !wait {
                        return Err((
                            format!(
                                "the build lock {} is held by another build: retry later (or pass --wait)",
                                p.display()
                            ),
                            LOCK_BUSY,
                        ));
                    }
                    eprintln!(
                        "[wsl-kernel] the build lock {} is held; retrying in {}s",
                        p.display(),
                        cfg.lock_retry_seconds
                    );
                    std::thread::sleep(std::time::Duration::from_secs(cfg.lock_retry_seconds));
                }
                Err(e) => return Err((format!("flock {}: {e}", p.display()), 1)),
            }
        }
    }

    #[cfg(not(unix))]
    pub fn acquire(_cfg: &Config, _wait: bool) -> Res<Self> {
        Err((
            "wsl-kernel build runs only inside MiOS-DEV (Linux)".into(),
            1,
        ))
    }
}

// ------------------------------------------------------------------ module closure + ABI

/// The modules to load for `want`, dependencies first: each is this build's ("built"), the running
/// kernel's own ("stock": present among its modules) or built in (skipped). `index` maps a module
/// name to (its file, its modinfo).
pub fn closure(
    want: &[String],
    index: &BTreeMap<String, (PathBuf, BTreeMap<String, String>)>,
    builtin: &BTreeSet<String>,
    stock: &BTreeSet<String>,
) -> Result<Vec<(String, bool)>, String> {
    let mut order: Vec<(String, bool)> = Vec::new();
    let mut seen = BTreeSet::new();
    fn visit(
        name: &str,
        index: &BTreeMap<String, (PathBuf, BTreeMap<String, String>)>,
        builtin: &BTreeSet<String>,
        stock: &BTreeSet<String>,
        seen: &mut BTreeSet<String>,
        stack: &mut Vec<String>,
        order: &mut Vec<(String, bool)>,
    ) -> Result<(), String> {
        if seen.contains(name) || builtin.contains(name) {
            return Ok(());
        }
        if stack.iter().any(|s| s == name) {
            return Err(format!("module dependency cycle through {name}"));
        }
        if stock.contains(name) {
            seen.insert(name.to_owned());
            order.push((name.to_owned(), false));
            return Ok(());
        }
        let (_, info) = index.get(name).ok_or_else(|| {
            format!("module {name} is neither built here, built in, nor a stock module")
        })?;
        stack.push(name.to_owned());
        for dep in info
            .get("depends")
            .map(|d| {
                d.split(',')
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
        {
            visit(
                &dep.replace('-', "_"),
                index,
                builtin,
                stock,
                seen,
                stack,
                order,
            )?;
        }
        stack.pop();
        seen.insert(name.to_owned());
        order.push((name.to_owned(), true));
        Ok(())
    }
    for w in want {
        let mut stack = Vec::new();
        visit(w, index, builtin, stock, &mut seen, &mut stack, &mut order)?;
    }
    Ok(order)
}

/// The CRCs the running kernel's stock modules were linked against, checked against the ones this
/// build's vmlinux exports, plus the stock vermagic every built module must carry.
pub fn abi_check(stock_kos: &[PathBuf], exported: &BTreeMap<String, (u32, String)>) -> AbiCheck {
    let mut a = AbiCheck::default();
    let mut checked = BTreeSet::new();
    for ko in stock_kos {
        let Ok(bytes) = fs::read(ko) else { continue };
        a.stock_modules += 1;
        if a.vermagic.is_empty() {
            if let Some(v) = modinfo(&bytes).get("vermagic") {
                a.vermagic = v.clone();
            }
        }
        for (sym, crc) in versions(&bytes) {
            let Some((want, owner)) = exported.get(&sym) else {
                continue;
            };
            if owner != "vmlinux" || !checked.insert(sym.clone()) {
                continue;
            }
            a.symbols += 1;
            if *want == crc {
                a.matched += 1;
            } else if a.mismatched.len() < 16 {
                a.mismatched
                    .push(format!("{sym}: running 0x{crc:08x}, build 0x{want:08x}"));
            }
        }
    }
    a
}

fn walk_kos(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = walkdir::WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "ko"))
        .map(|e| e.into_path())
        .collect();
    out.sort();
    out
}

fn builtin_modules(modules_dir: &Path) -> BTreeSet<String> {
    fs::read_to_string(modules_dir.join("modules.builtin"))
        .map(|t| {
            t.lines()
                .filter_map(|l| module_name_of(Path::new(l.trim())))
                .collect()
        })
        .unwrap_or_default()
}

// ------------------------------------------------------------------ git

fn ls_remote(repo: &str, pattern: &str) -> Result<Vec<String>, String> {
    let out = run_cmd(
        Command::new("git").args(["ls-remote", "--tags", repo, pattern]),
        "git ls-remote",
    )?;
    Ok(out
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter_map(|r| r.strip_prefix("refs/tags/"))
        .map(str::to_owned)
        .collect())
}

/// The source tag a build fetches: the running kernel's own (modules) or the newest one (kernel).
fn source_tag(
    cfg: &Config,
    mode: Mode,
    running: &str,
    remote: bool,
) -> Result<(String, Option<String>), String> {
    let latest = if remote || mode == Mode::Kernel {
        let tags = ls_remote(&cfg.repo, &format!("refs/tags/{}*", cfg.tag_prefix))?;
        wsl_kms::latest_tag(cfg, &tags)
    } else {
        None
    };
    match mode {
        Mode::Modules => {
            let v = version_of(running).ok_or_else(|| {
                format!("the running kernel release {running:?} carries no WSL version (not a WSL guest?)")
            })?;
            Ok((wsl_kms::tag_for(cfg, v), latest))
        }
        Mode::Kernel => latest.clone().map(|t| (t, latest)).ok_or_else(|| {
            format!(
                "no {}* tag in {} for series {:?}",
                cfg.tag_prefix, cfg.repo, cfg.series
            )
        }),
    }
}

// ------------------------------------------------------------------ verbs

fn resolve_mode(cfg: &Config, o: &Opts) -> Result<Mode, String> {
    match &o.mode {
        Some(m) => Mode::parse(m),
        None => Ok(cfg.mode),
    }
}

fn work_dir(cfg: &Config, o: &Opts) -> PathBuf {
    o.work_dir
        .clone()
        .unwrap_or_else(|| PathBuf::from(&cfg.work_dir))
}

fn fragments(cfg: &Config, mode: Mode) -> Vec<Fragment> {
    match mode {
        Mode::Modules => cfg.modules_config.clone(),
        Mode::Kernel => {
            let mut f = cfg.kernel_config.clone();
            f.push(Fragment {
                symbol: "CONFIG_LOCALVERSION".into(),
                value: format!("\"{}\"", cfg.kernel_localversion),
            });
            f.push(Fragment {
                symbol: "CONFIG_LOCALVERSION_AUTO".into(),
                value: "n".into(),
            });
            f
        }
    }
}

fn plan(cfg: &Config, o: &Opts) -> Result<serde_json::Value, String> {
    let mode = resolve_mode(cfg, o)?;
    let running = wsl_kms::release(&o.proc_);
    let work = work_dir(cfg, o);
    // Offline unless --remote: the kernel mode's tag is the newest one, known only by asking the repo.
    let (tag, latest) = if mode == Mode::Kernel && !o.remote {
        (None, None)
    } else {
        let (t, l) = source_tag(cfg, mode, &running, o.remote)?;
        (Some(t), l)
    };
    Ok(json!({
        "object": "mios.wsl_kernel.plan",
        "mode": mode.as_str(),
        "kms": cfg.kms,
        "running_release": running,
        "tag": tag,
        "latest_tag": latest,
        "repo": cfg.repo,
        "base_config": match mode { Mode::Modules => "/proc/config.gz".to_string(), Mode::Kernel => cfg.kernel_base_config.clone() },
        "fragment": fragments(cfg, mode).iter().map(Fragment::line).collect::<Vec<_>>(),
        "load": cfg.load,
        "builder": {"image": builder_tag(cfg), "containerfile": containerfile(cfg)},
        "work_dir": work,
        "stage_dir": work.join("stage").join(mode.as_str()),
        "store_dir": cfg.store_dir,
        "build_lock": BuildLock::path(cfg).ok(),
        "restarts_wsl": mode == Mode::Kernel,
    }))
}

#[cfg(unix)]
fn private_dir(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(p)
        .map_err(|e| format!("{}: {e}", p.display()))
}

#[cfg(not(unix))]
fn private_dir(p: &Path) -> Result<(), String> {
    fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn copy_tree(src: &Path, dst: &Path) -> Result<u64, String> {
    let mut files = 0;
    for e in walkdir::WalkDir::new(src).follow_links(false) {
        let e = e.map_err(|e| e.to_string())?;
        let rel = e.path().strip_prefix(src).map_err(|e| e.to_string())?;
        let to = dst.join(rel);
        let ft = e.file_type();
        if ft.is_dir() {
            fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        } else if ft.is_file() {
            fs::copy(e.path(), &to).map_err(|e| format!("{}: {e}", to.display()))?;
        } else if ft.is_symlink() {
            #[cfg(unix)]
            {
                let target = fs::read_link(e.path()).map_err(|e| e.to_string())?;
                std::os::unix::fs::symlink(target, &to)
                    .map_err(|e| format!("{}: {e}", to.display()))?;
            }
        }
        files += 1;
    }
    Ok(files)
}

fn build(cfg: &Config, o: &Opts) -> Res<Manifest> {
    let mode = e1(resolve_mode(cfg, o))?;
    let running = wsl_kms::release(&o.proc_);
    let work = work_dir(cfg, o);
    let (tag, latest) = e1(source_tag(cfg, mode, &running, o.remote))?;
    if mode == Mode::Modules {
        // The running kernel's own tag must exist: a module build links against exactly that source.
        let found = e1(ls_remote(&cfg.repo, &format!("refs/tags/{tag}")))?;
        if !found.iter().any(|t| t == &tag) {
            return Err((
                format!(
                    "{} has no tag {tag} for the running kernel {running}: mode = \"kernel\" builds the latest tag{} instead",
                    cfg.repo,
                    latest.map(|l| format!(" ({l})")).unwrap_or_default()
                ),
                1,
            ));
        }
        if let Some(l) = &latest {
            if l != &tag {
                eprintln!("[wsl-kernel] note: the newest tag is {l}; WSL runs {tag} (a WSL update brings it, or mode = \"kernel\")");
            }
        }
    }
    let src = work.join("src").join(&tag);
    let out = work.join("build").join(mode.as_str()).join(&tag);
    e1(private_dir(&work))?;
    if !src.join(".git").is_dir() {
        e1(private_dir(src.parent().unwrap_or(&work)))?;
        eprintln!("[wsl-kernel] fetching {} {tag}", cfg.repo);
        e1(run_cmd(
            Command::new("git")
                .args([
                    "clone",
                    "--quiet",
                    "--depth",
                    "1",
                    "--single-branch",
                    "--branch",
                    tag.as_str(),
                    cfg.repo.as_str(),
                ])
                .arg(&src),
            "git clone",
        ))?;
    }
    let commit = e1(run_cmd(
        Command::new("git")
            .arg("-C")
            .arg(&src)
            .args(["rev-parse", "HEAD"]),
        "git rev-parse",
    ))?;
    // The heavy phase (toolchain image, kernel build, module install) runs under the build lock.
    let lock = BuildLock::acquire(cfg, o.wait)?;
    let image = builder_tag(cfg);
    let ctx = work.join("builder");
    e1(private_dir(&ctx))?;
    e1(fs::write(ctx.join("Containerfile"), containerfile(cfg)).map_err(|e| e.to_string()))?;
    eprintln!(
        "[wsl-kernel] builder image {image} (base {}, pulled when newer)",
        cfg.builder_image
    );
    e1(run_cmd(
        Command::new("podman")
            .args([
                "build",
                "--quiet",
                "--pull=newer",
                "-t",
                image.as_str(),
                "-f",
            ])
            .arg(ctx.join("Containerfile"))
            .arg(&ctx),
        "podman build (builder)",
    ))?;
    let base = match mode {
        Mode::Modules => {
            let gz = e1(fs::read(o.proc_.join("config.gz")).map_err(|e| {
                format!(
                    "{}/config.gz: {e} (the running kernel's config)",
                    o.proc_.display()
                )
            }))?;
            let mut text = String::new();
            e1(flate2::read::GzDecoder::new(&gz[..])
                .read_to_string(&mut text)
                .map_err(|e| format!("config.gz: {e}")))?;
            text
        }
        Mode::Kernel => e1(fs::read_to_string(src.join(&cfg.kernel_base_config))
            .map_err(|e| format!("{}: {e}", cfg.kernel_base_config)))?,
    };
    let frags = fragments(cfg, mode);
    e1(private_dir(&out))?;
    e1(fs::write(out.join(".config"), merge_config(&base, &frags)).map_err(|e| e.to_string()))?;
    let o_arg = format!("O={}", out.display());
    e1(in_builder(
        &image,
        &work,
        &src,
        &[
            "make".into(),
            "-s".into(),
            o_arg.clone(),
            "olddefconfig".into(),
        ],
        "olddefconfig",
    ))?;
    let new_text = e1(fs::read_to_string(out.join(".config")).map_err(|e| e.to_string()))?;
    let (base_cfg, new_cfg) = (parse_config(&base), parse_config(&new_text));
    let lost: Vec<String> = frags
        .iter()
        .filter(|f| new_cfg.get(&f.symbol).map(String::as_str).unwrap_or("n") != f.value)
        .map(|f| {
            format!(
                "{} (wanted {}, got {})",
                f.symbol,
                f.value,
                new_cfg.get(&f.symbol).map(String::as_str).unwrap_or("n")
            )
        })
        .collect();
    if !lost.is_empty() {
        return Err((
            format!(
                "Kconfig did not keep the fragment (unmet dependencies): {}",
                lost.join(", ")
            ),
            1,
        ));
    }
    let delta = config_delta(&base_cfg, &new_cfg);
    let compiler = new_cfg
        .get("CONFIG_CC_VERSION_TEXT")
        .cloned()
        .unwrap_or_default();
    if mode == Mode::Modules {
        let want = base_cfg
            .get("CONFIG_CC_VERSION_TEXT")
            .cloned()
            .unwrap_or_default();
        if want != compiler {
            return Err((
                format!("the builder's compiler {compiler} is not the running kernel's {want}: set [wsl2.kernel].builder_image to that toolchain"),
                1,
            ));
        }
        let refused = module_refusals(&base_cfg, &new_cfg);
        if !refused.is_empty() {
            return Err((
                format!(
                    "the module fragment changes the running kernel's built-in configuration ({}): use mode = \"kernel\"",
                    refused.join("; ")
                ),
                1,
            ));
        }
    }
    let release = e1(in_builder(
        &image,
        &work,
        &src,
        &[
            "make".into(),
            "-s".into(),
            o_arg.clone(),
            "kernelrelease".into(),
        ],
        "kernelrelease",
    ))?
    .lines()
    .last()
    .unwrap_or_default()
    .trim()
    .to_owned();
    if mode == Mode::Modules && release != running {
        return Err((
            format!("tag {tag} builds release {release}, but the running kernel is {running}"),
            1,
        ));
    }
    let jobs = o
        .jobs
        .filter(|j| *j > 0)
        .or((cfg.jobs > 0).then_some(cfg.jobs))
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get() as u32)
                .unwrap_or(1)
        });
    e1(in_builder(
        &image,
        &work,
        &src,
        &[
            "make".into(),
            "-s".into(),
            o_arg.clone(),
            format!("-j{jobs}"),
            "all".into(),
        ],
        "kernel build",
    ))?;
    let inst = work.join("install").join(mode.as_str()).join(&release);
    if inst.exists() {
        e1(fs::remove_dir_all(&inst).map_err(|e| e.to_string()))?;
    }
    e1(private_dir(&inst))?;
    e1(in_builder(
        &image,
        &work,
        &src,
        &[
            "make".into(),
            "-s".into(),
            o_arg.clone(),
            format!("INSTALL_MOD_PATH={}", inst.display()),
            "INSTALL_MOD_STRIP=1".into(),
            "modules_install".into(),
        ],
        "modules_install",
    ))?;
    if mode == Mode::Kernel {
        e1(in_builder(
            &image,
            &work,
            &src,
            &[
                "make".into(),
                "-s".into(),
                o_arg.clone(),
                format!("INSTALL_HDR_PATH={}", inst.join("headers").display()),
                "headers_install".into(),
            ],
            "headers_install",
        ))?;
    }
    drop(lock);

    let stage = work.join("stage").join(mode.as_str()).join(&release);
    if stage.exists() {
        e1(fs::remove_dir_all(&stage).map_err(|e| e.to_string()))?;
    }
    e1(private_dir(&stage))?;
    let mods_dir = inst.join("lib/modules").join(&release);
    let mut manifest = Manifest {
        object: Manifest::OBJECT.into(),
        mode,
        release: release.clone(),
        tag: tag.clone(),
        source_commit: commit,
        builder_image: format!("{image} ({})", cfg.builder_image),
        compiler,
        config: frags.iter().map(Fragment::line).collect(),
        config_delta: delta,
        modules: Vec::new(),
        abi: None,
        artifacts: BTreeMap::new(),
    };
    match mode {
        Mode::Modules => {
            let running_mods = PathBuf::from("/lib/modules").join(&running);
            let stock_kos = walk_kos(&running_mods.join("kernel"));
            let stock: BTreeSet<String> =
                stock_kos.iter().filter_map(|p| module_name_of(p)).collect();
            let builtin = builtin_modules(&running_mods);
            let mut index = BTreeMap::new();
            for ko in walk_kos(&mods_dir) {
                let bytes = e1(fs::read(&ko).map_err(|e| e.to_string()))?;
                let info = modinfo(&bytes);
                if let Some(name) = info.get("name").cloned().or_else(|| module_name_of(&ko)) {
                    index.insert(name, (ko, info));
                }
            }
            let order = e1(closure(&cfg.load, &index, &builtin, &stock))?;
            let exported = symvers(&e1(fs::read_to_string(out.join("Module.symvers"))
                .map_err(|e| format!("Module.symvers: {e}")))?);
            let abi = abi_check(&stock_kos, &exported);
            for (name, built) in order {
                if !built {
                    manifest.modules.push(ModuleEntry {
                        name,
                        source: "stock".into(),
                        file: String::new(),
                        sha256: String::new(),
                        vermagic: String::new(),
                        depends: Vec::new(),
                    });
                    continue;
                }
                let (path, info) = &index[&name];
                let vermagic = info.get("vermagic").cloned().unwrap_or_default();
                if !abi.vermagic.is_empty() && vermagic.trim() != abi.vermagic.trim() {
                    return Err((
                        format!(
                            "{name}.ko vermagic {vermagic:?} is not the running kernel's {:?}",
                            abi.vermagic
                        ),
                        1,
                    ));
                }
                let file = format!("{name}.ko");
                e1(fs::copy(path, stage.join(&file))
                    .map(|_| ())
                    .map_err(|e| e.to_string()))?;
                manifest.modules.push(ModuleEntry {
                    sha256: e1(sha256_file(&stage.join(&file)))?,
                    name: name.clone(),
                    source: "built".into(),
                    file,
                    vermagic,
                    depends: info
                        .get("depends")
                        .map(|d| {
                            d.split(',')
                                .filter(|x| !x.is_empty())
                                .map(|x| x.replace('-', "_"))
                                .collect()
                        })
                        .unwrap_or_default(),
                });
            }
            if !abi.mismatched.is_empty() || (abi.stock_modules > 0 && abi.symbols == 0) {
                let detail = if abi.mismatched.is_empty() {
                    "no exported symbol could be compared".to_string()
                } else {
                    abi.mismatched.join("; ")
                };
                return Err((format!("this build's symbol versions do not match the running kernel ({detail}): insmod would refuse it; use mode = \"kernel\""), 1));
            }
            manifest.abi = Some(abi);
        }
        Mode::Kernel => {
            let image_file = out.join("arch/x86/boot/bzImage");
            e1(fs::copy(&image_file, stage.join("bzImage"))
                .map(|_| ())
                .map_err(|e| format!("bzImage: {e}")))?;
            // The modules VHD WSL mounts for this kernel: <release>/{modules,linux-headers,perf} in ext4.
            let vhd_root = work.join("vhd").join(&release);
            if vhd_root.exists() {
                e1(fs::remove_dir_all(&vhd_root).map_err(|e| e.to_string()))?;
            }
            let art = vhd_root.join(&release);
            let mut files = e1(copy_tree(&mods_dir, &art.join("modules")))?;
            for l in ["build", "source"] {
                let _ = fs::remove_file(art.join("modules").join(l));
            }
            files += e1(copy_tree(&inst.join("headers"), &art.join("linux-headers")))?;
            e1(private_dir(&art.join("perf")))?;
            let size: u64 = walkdir::WalkDir::new(&vhd_root)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum::<u64>()
                + (256 << 20);
            let img = work.join("vhd").join(format!("{release}.img"));
            let _ = fs::remove_file(&img);
            e1(run_cmd(
                Command::new("mke2fs")
                    .args(["-q", "-L", "", "-d"])
                    .arg(&vhd_root)
                    .arg("-N")
                    .arg((files + 4096).to_string())
                    .args(["-b", "1024", "-t", "ext4"])
                    .arg(&img)
                    .arg((size / 1024).to_string()),
                "mke2fs (modules VHD)",
            ))?;
            e1(run_cmd(
                Command::new("qemu-img")
                    .args(["convert", "-O", "vhdx"])
                    .arg(&img)
                    .arg(stage.join("modules.vhdx")),
                "qemu-img convert (modules VHD)",
            ))?;
            let _ = fs::remove_file(&img);
            for a in ["bzImage", "modules.vhdx"] {
                manifest
                    .artifacts
                    .insert(a.into(), e1(sha256_file(&stage.join(a)))?);
            }
        }
    }
    let text = e1(serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string()))?;
    e1(fs::write(stage.join(MANIFEST), text + "\n").map_err(|e| e.to_string()))?;
    Ok(manifest)
}

#[cfg(unix)]
fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

#[cfg(not(unix))]
fn euid() -> u32 {
    u32::MAX
}

/// A file `install` may read from the builder's stage: a regular file (never a symlink), not
/// writable by group or others.
fn stage_file_ok(p: &Path) -> Result<(), String> {
    let m = fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if !m.file_type().is_file() {
        return Err(format!("{} is not a regular file", p.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if m.permissions().mode() & 0o022 != 0 {
            return Err(format!("{} is writable by group or others", p.display()));
        }
    }
    Ok(())
}

fn write_file(dst: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = dst.with_extension("mios-tmp");
    fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    }
    fs::rename(&tmp, dst).map_err(|e| format!("{}: {e}", dst.display()))
}

fn newest_staged(dir: &Path) -> Option<String> {
    let mut r: Vec<String> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join(MANIFEST).is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    r.sort_by_key(|x| wsl_kms::version_key(version_of(x).unwrap_or("0")));
    r.pop()
}

fn install(cfg: &Config, root: &Path, o: &Opts) -> Res<serde_json::Value> {
    if root == Path::new("/") && euid() != 0 && !o.dry_run {
        return Err((
            "install writes the root-owned store: run it with sudo".into(),
            1,
        ));
    }
    let mode = e1(resolve_mode(cfg, o))?;
    let staged = work_dir(cfg, o).join("stage").join(mode.as_str());
    let release = match (&o.release, mode) {
        (Some(r), _) => r.clone(),
        (None, Mode::Modules) => wsl_kms::release(&o.proc_),
        (None, Mode::Kernel) => newest_staged(&staged)
            .ok_or_else(|| (format!("nothing staged under {}", staged.display()), 1))?,
    };
    if version_of(&release).is_none() || release.contains('/') {
        return Err((format!("{release:?} is not a kernel release"), 1));
    }
    let src = staged.join(&release);
    e1(stage_file_ok(&src.join(MANIFEST)))?;
    let man = e1(Manifest::read(&src))?;
    if man.mode != mode || man.release != release {
        return Err((
            format!(
                "{} holds a {} build of {}, not {} {release}",
                src.display(),
                man.mode.as_str(),
                man.release,
                mode.as_str()
            ),
            1,
        ));
    }
    let mut files: Vec<(String, String)> = man
        .modules
        .iter()
        .filter(|m| m.source == "built")
        .map(|m| (m.file.clone(), m.sha256.clone()))
        .collect();
    files.extend(man.artifacts.iter().map(|(k, v)| (k.clone(), v.clone())));
    let dst = cfg.store_for(root, mode, &release);
    if o.dry_run {
        return Ok(
            json!({"object": "mios.wsl_kernel.install", "dry_run": true, "from": src, "to": dst, "files": files.iter().map(|f| &f.0).collect::<Vec<_>>()}),
        );
    }
    e1(private_dir(&dst))?;
    for (file, sha) in &files {
        e1(stage_file_ok(&src.join(file)))?;
        let bytes = e1(fs::read(src.join(file)).map_err(|e| e.to_string()))?;
        if hex(&Sha256::digest(&bytes)) != *sha {
            return Err((
                format!(
                    "{file}: its sha256 is not the manifest's (the stage changed after the build)"
                ),
                1,
            ));
        }
        e1(write_file(&dst.join(file), &bytes))?;
    }
    let _ = fs::remove_file(dst.join(LOAD_RESULT));
    let text = e1(fs::read(src.join(MANIFEST)).map_err(|e| e.to_string()))?;
    e1(write_file(&dst.join(MANIFEST), &text))?;
    let next = match mode {
        Mode::Modules => vec![format!("sudo systemctl start {}", cfg.load_unit), format!("systemctl --user start {}", cfg.desktop_unit)],
        Mode::Kernel => vec![
            format!("Windows host (operator's OK: restarts every WSL distro): build-mios.ps1 Set-MiosWslKernel copies {release} to %LOCALAPPDATA%/{} and points .wslconfig kernel= / kernelModules= at it", cfg.windows_dir),
            "then `wsl --shutdown` and start MiOS-DEV again".to_string(),
        ],
    };
    Ok(
        json!({"object": "mios.wsl_kernel.install", "mode": mode.as_str(), "release": release, "dir": dst, "files": files.iter().map(|f| &f.0).collect::<Vec<_>>(), "next": next}),
    )
}

/// The runtime udev rule naming the vkms card with [desktop.hyprland.hardware_profiles.igpu].device (wsl_kms::DEVICE_ALIAS_KEY).
pub fn udev_rule(cfg: &Config) -> String {
    format!(
        "# Written by `mios-gen wsl-kernel load` from /usr/share/mios/mios.toml [wsl2.kernel] -- runtime only, WSL guests only.\n\
         # The MiOS desktop's hardware profile opens {alias}: on MiOS-DEV that is the virtual KMS device.\n\
         SUBSYSTEM==\"drm\", KERNEL==\"card[0-9]*\", KERNELS==\"vkms\", SYMLINK+=\"{link}\"\n",
        alias = cfg.device_alias,
        link = cfg.alias_symlink()
    )
}

#[cfg(unix)]
fn root_owned(p: &Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let m = fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if m.uid() != 0 || m.permissions().mode() & 0o022 != 0 || m.file_type().is_symlink() {
        return Err(format!("{} must be root-owned and not group/world-writable (re-run `sudo mios-gen wsl-kernel install`)", p.display()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn root_owned(_p: &Path) -> Result<(), String> {
    Ok(())
}

fn loadable(cfg: &Config, root: &Path, o: &Opts) -> Result<String, String> {
    let st = wsl_kms::status(cfg, root, &o.sys, &o.proc_);
    if !st.wsl {
        return Err("not a WSL guest".into());
    }
    if cfg.kms == "none" {
        return Err("[wsl2].kms = \"none\"".into());
    }
    if o.sys.join("module/vkms").is_dir() {
        return Ok("vkms is in the kernel: the udev alias is all that is written".into());
    }
    let dir = cfg.store_for(root, Mode::Modules, &st.release);
    if dir.join(MANIFEST).is_file() {
        Ok(format!("vkms modules for {} are installed", st.release))
    } else {
        Err(st
            .missing
            .unwrap_or_else(|| format!("nothing installed for {}", st.release)))
    }
}

fn load(cfg: &Config, root: &Path, o: &Opts) -> Res<serde_json::Value> {
    if root == Path::new("/") && euid() != 0 && !o.dry_run {
        return Err((
            "load inserts kernel modules: it runs as root (mios-wsl-kms.service)".into(),
            1,
        ));
    }
    e1(loadable(cfg, root, o))?;
    let release = wsl_kms::release(&o.proc_);
    let rule_path = root.join(cfg.udev_rule.trim_start_matches('/'));
    let rule = udev_rule(cfg);
    let mut steps: Vec<Vec<String>> = Vec::new();
    let dir = cfg.store_for(root, Mode::Modules, &release);
    if !o.sys.join("module/vkms").is_dir() {
        if root == Path::new("/") {
            e1(root_owned(&dir))?;
            e1(root_owned(&dir.join(MANIFEST)))?;
        }
        let man = e1(Manifest::read(&dir))?;
        if man.release != release {
            return Err((
                format!(
                    "{} holds a build of {}, not {release}",
                    dir.display(),
                    man.release
                ),
                1,
            ));
        }
        for m in &man.modules {
            if o.sys.join("module").join(&m.name).is_dir() {
                continue;
            }
            if m.source == "stock" {
                steps.push(vec!["modprobe".into(), m.name.clone()]);
                continue;
            }
            let file = dir.join(&m.file);
            if root == Path::new("/") {
                e1(root_owned(&file))?;
            }
            if e1(sha256_file(&file))? != m.sha256 {
                return Err((
                    format!("{}: sha256 differs from the manifest", file.display()),
                    1,
                ));
            }
            let mut argv = vec!["insmod".to_string(), file.display().to_string()];
            argv.extend(cfg.module_params.get(&m.name).cloned().unwrap_or_default());
            steps.push(argv);
        }
    }
    if o.dry_run {
        return Ok(
            json!({"object": "mios.wsl_kernel.load", "dry_run": true, "release": release, "udev_rule": rule_path, "rule": rule, "commands": steps}),
        );
    }
    if let Some(parent) = rule_path.parent() {
        e1(fs::create_dir_all(parent).map_err(|e| e.to_string()))?;
    }
    e1(write_file(&rule_path, rule.as_bytes()))?;
    let _ = run_cmd(
        Command::new("udevadm").args(["control", "--reload"]),
        "udevadm control --reload",
    );
    for argv in &steps {
        if let Err(e) = run_cmd(Command::new(&argv[0]).args(&argv[1..]), &argv.join(" ")) {
            let r = LoadResult {
                ok: false,
                error: format!("{e} (journalctl -k names the refused symbol)"),
            };
            let _ = write_file(
                &dir.join(LOAD_RESULT),
                serde_json::to_string(&r).unwrap_or_default().as_bytes(),
            );
            return Err((r.error, 1));
        }
    }
    if dir.is_dir() {
        let r = LoadResult {
            ok: true,
            error: String::new(),
        };
        let _ = write_file(
            &dir.join(LOAD_RESULT),
            serde_json::to_string(&r).unwrap_or_default().as_bytes(),
        );
    }
    let _ = run_cmd(
        Command::new("udevadm").args(["trigger", "--subsystem-match=drm", "--action=add"]),
        "udevadm trigger",
    );
    let _ = run_cmd(
        Command::new("udevadm").args(["settle", "--timeout=10"]),
        "udevadm settle",
    );
    let st = wsl_kms::status(cfg, root, &o.sys, &o.proc_);
    Ok(
        json!({"object": "mios.wsl_kernel.load", "release": release, "commands": steps, "card": st.card, "alias_target": st.alias_target, "ready": st.ready, "missing": st.missing}),
    )
}

#[cfg(unix)]
fn real_uid() -> u32 {
    rustix::process::getuid().as_raw()
}

#[cfg(not(unix))]
fn real_uid() -> u32 {
    u32::MAX
}

fn ready(cfg: &Config, root: &Path, o: &Opts) -> Result<String, String> {
    if real_uid() != cfg.operator_uid {
        return Err(format!(
            "uid {} is not the desktop operator ([remote.vnc].operator_uid = {})",
            real_uid(),
            cfg.operator_uid
        ));
    }
    let st = wsl_kms::status(cfg, root, &o.sys, &o.proc_);
    match st.missing {
        None => Ok(format!(
            "{} ({}) is the MiOS desktop's KMS device",
            cfg.device_alias,
            st.card.unwrap_or_default()
        )),
        Some(m) => Err(m),
    }
}

fn remove(cfg: &Config, root: &Path, o: &Opts) -> Res<serde_json::Value> {
    if root == Path::new("/") && euid() != 0 && !o.dry_run {
        return Err((
            "remove unloads modules and deletes the root-owned store: run it with sudo".into(),
            1,
        ));
    }
    let mode = e1(resolve_mode(cfg, o))?;
    let release = o
        .release
        .clone()
        .unwrap_or_else(|| wsl_kms::release(&o.proc_));
    if version_of(&release).is_none() || release.contains('/') {
        return Err((format!("{release:?} is not a kernel release"), 1));
    }
    let dir = cfg.store_for(root, mode, &release);
    let mut steps: Vec<Vec<String>> = Vec::new();
    if mode == Mode::Modules && release == wsl_kms::release(&o.proc_) {
        if let Ok(man) = Manifest::read(&dir) {
            for m in man.modules.iter().rev().filter(|m| m.source == "built") {
                if o.sys.join("module").join(&m.name).is_dir() {
                    steps.push(vec!["rmmod".into(), m.name.clone()]);
                }
            }
        }
    }
    let rule = root.join(cfg.udev_rule.trim_start_matches('/'));
    if o.dry_run {
        return Ok(
            json!({"object": "mios.wsl_kernel.remove", "dry_run": true, "release": release, "commands": steps, "delete": [dir, rule]}),
        );
    }
    for argv in &steps {
        e1(
            run_cmd(Command::new(&argv[0]).args(&argv[1..]), &argv.join(" ")).map_err(|e| {
                format!(
                    "{e}: stop the MiOS desktop ({}) first, it holds the vkms device",
                    cfg.desktop_unit
                )
            }),
        )?;
    }
    if dir.is_dir() {
        e1(fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display())))?;
    }
    if mode == Mode::Modules && rule.exists() {
        let _ = fs::remove_file(&rule);
        let _ = run_cmd(
            Command::new("udevadm").args(["control", "--reload"]),
            "udevadm control --reload",
        );
    }
    let mut next = Vec::new();
    if mode == Mode::Kernel {
        next.push("Windows host: build-mios.ps1 Set-MiosWslKernel -Revert restores the recorded .wslconfig kernel= / kernelModules= (operator's OK, then wsl --shutdown)".to_string());
    }
    Ok(
        json!({"object": "mios.wsl_kernel.remove", "release": release, "commands": steps, "deleted": dir, "next": next}),
    )
}

pub fn run(root: &Path, action: &str, o: Opts) -> Res<()> {
    let data: Value =
        mios_resolver::resolve_merged(Some(root), false).map_err(|e| (e.to_string(), 1))?;
    let cfg = e1(Config::from_ssot(&data))?
        .ok_or_else(|| ("[wsl2.kernel] is not declared in the SSOT".to_string(), 1))?;
    let print =
        |v: &serde_json::Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match action {
        "plan" => print(&e1(plan(&cfg, &o))?),
        "build" => {
            let m = build(&cfg, &o)?;
            print(&e1(serde_json::to_value(&m).map_err(|e| e.to_string()))?);
            eprintln!(
                "[wsl-kernel] staged {} {} under {}: next `sudo mios-gen wsl-kernel install{}`",
                m.mode.as_str(),
                m.release,
                work_dir(&cfg, &o).join("stage").display(),
                if m.mode == Mode::Kernel {
                    " --mode kernel"
                } else {
                    ""
                }
            );
        }
        "install" => print(&install(&cfg, root, &o)?),
        "load" => print(&load(&cfg, root, &o)?),
        "loadable" => eprintln!("[wsl-kernel] {}", e1(loadable(&cfg, root, &o))?),
        "ready" => eprintln!("[wsl-kernel] {}", e1(ready(&cfg, root, &o))?),
        "status" => print(&e1(serde_json::to_value(wsl_kms::status(
            &cfg, root, &o.sys, &o.proc_,
        ))
        .map_err(|e| e.to_string()))?),
        "remove" => print(&remove(&cfg, root, &o)?),
        other => return Err((format!("unknown action {other:?}"), 2)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal ELF64 LE relocatable with the given sections (index 0 null, last = .shstrtab).
    fn fake_elf(sections: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut shstr = vec![0u8];
        let mut names = Vec::new();
        for (n, _) in sections {
            names.push(shstr.len());
            shstr.extend_from_slice(n.as_bytes());
            shstr.push(0);
        }
        let shstr_name = shstr.len();
        shstr.extend_from_slice(b".shstrtab\0");
        let mut body = vec![0u8; 64];
        let mut offs = Vec::new();
        for (_, data) in sections {
            offs.push(body.len());
            body.extend_from_slice(data);
        }
        let shstr_off = body.len();
        body.extend_from_slice(&shstr);
        while !body.len().is_multiple_of(8) {
            body.push(0);
        }
        let shoff = body.len();
        let mut sh = |name: usize, off: usize, size: usize| {
            let mut e = vec![0u8; 64];
            e[0..4].copy_from_slice(&(name as u32).to_le_bytes());
            e[4..8].copy_from_slice(&1u32.to_le_bytes());
            e[24..32].copy_from_slice(&(off as u64).to_le_bytes());
            e[32..40].copy_from_slice(&(size as u64).to_le_bytes());
            body.extend_from_slice(&e);
        };
        sh(0, 0, 0);
        for (i, (_, data)) in sections.iter().enumerate() {
            sh(names[i], offs[i], data.len());
        }
        sh(shstr_name, shstr_off, shstr.len());
        body[..4].copy_from_slice(b"\x7fELF");
        body[4] = 2;
        body[5] = 1;
        body[0x28..0x30].copy_from_slice(&(shoff as u64).to_le_bytes());
        body[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        let n = sections.len() + 2;
        body[0x3c..0x3e].copy_from_slice(&(n as u16).to_le_bytes());
        body[0x3e..0x40].copy_from_slice(&((n - 1) as u16).to_le_bytes());
        body
    }

    fn versions_section(entries: &[(&str, u32)]) -> Vec<u8> {
        let mut v = Vec::new();
        for (name, crc) in entries {
            let mut e = vec![0u8; 64];
            e[..8].copy_from_slice(&u64::from(*crc).to_le_bytes());
            e[8..8 + name.len()].copy_from_slice(name.as_bytes());
            v.extend_from_slice(&e);
        }
        v
    }

    const VERMAGIC: &str = "6.18.58.1-microsoft-standard-WSL2 SMP preempt mod_unload modversions ";

    #[test]
    fn modinfo_and_modversions_come_from_the_elf_sections() {
        let info = format!("license=GPL\0depends=drm_kms_helper\0name=vkms\0vermagic={VERMAGIC}\0")
            .into_bytes();
        let elf = fake_elf(&[
            (".text", vec![0x90; 16]),
            (".modinfo", info),
            (
                "__versions",
                versions_section(&[("drm_dev_alloc", 0xdead_beef), ("kmalloc_caches", 7)]),
            ),
        ]);
        let m = modinfo(&elf);
        assert_eq!(m["name"], "vkms");
        assert_eq!(m["depends"], "drm_kms_helper");
        assert_eq!(m["vermagic"], VERMAGIC);
        assert_eq!(
            versions(&elf),
            vec![
                ("drm_dev_alloc".to_string(), 0xdead_beef),
                ("kmalloc_caches".to_string(), 7)
            ]
        );
        assert!(modinfo(b"not an elf").is_empty());
        assert!(
            elf_section(&elf[..80], ".modinfo").is_none(),
            "a truncated file reads nothing"
        );
    }

    #[test]
    fn a_module_fragment_may_only_add_modules() {
        let base = "CONFIG_DRM=y\n# CONFIG_DRM_VKMS is not set\nCONFIG_HZ=250\n# CONFIG_DRM_FBDEV_EMULATION is not set\n";
        let frags = vec![
            Fragment::parse("CONFIG_DRM_VKMS=m").unwrap(),
            Fragment::parse("CONFIG_DRM_FBDEV_EMULATION=n").unwrap(),
        ];
        let merged = merge_config(base, &frags);
        assert_eq!(merged.matches("CONFIG_DRM_VKMS").count(), 1, "{merged}");
        assert!(merged.ends_with("CONFIG_DRM_VKMS=m\n# CONFIG_DRM_FBDEV_EMULATION is not set\n"));
        let (b, mut n) = (parse_config(base), parse_config(&merged));
        // olddefconfig opened helper options the base never had: allowed (they are modules).
        n.insert("CONFIG_DRM_KMS_HELPER".into(), "m".into());
        n.insert("CONFIG_DRM_CLIENT_LOG".into(), "n".into());
        assert_eq!(
            config_delta(&b, &n),
            vec!["CONFIG_DRM_KMS_HELPER: - -> m", "CONFIG_DRM_VKMS: n -> m"]
        );
        assert!(module_refusals(&b, &n).is_empty());
        // Any change to what the running kernel built in is refused.
        n.insert("CONFIG_HZ".into(), "1000".into());
        n.insert("CONFIG_DRM".into(), "m".into());
        assert_eq!(
            module_refusals(&b, &n),
            vec!["CONFIG_DRM: y -> m", "CONFIG_HZ: 250 -> 1000"]
        );
    }

    #[test]
    fn the_closure_loads_dependencies_first_and_skips_built_in_ones() {
        let mut index = BTreeMap::new();
        let info = |deps: &str| BTreeMap::from([("depends".to_string(), deps.to_string())]);
        index.insert(
            "vkms".to_string(),
            (
                PathBuf::from("vkms.ko"),
                info("drm_kms_helper,drm_shmem_helper"),
            ),
        );
        index.insert(
            "drm_kms_helper".to_string(),
            (
                PathBuf::from("drm_kms_helper.ko"),
                info("drm-display-helper"),
            ),
        );
        index.insert(
            "drm_display_helper".to_string(),
            (PathBuf::from("x.ko"), info("")),
        );
        let builtin = BTreeSet::from(["drm_shmem_helper".to_string()]);
        let stock = BTreeSet::from(["drm_display_helper".to_string()]);
        let order = closure(&["vkms".into()], &index, &builtin, &stock).unwrap();
        assert_eq!(
            order,
            vec![
                ("drm_display_helper".into(), false),
                ("drm_kms_helper".into(), true),
                ("vkms".into(), true)
            ]
        );
        let err =
            closure(&["vkms".into()], &index, &BTreeSet::new(), &BTreeSet::new()).unwrap_err();
        assert!(err.contains("drm_shmem_helper"), "{err}");
        index.insert(
            "drm_display_helper".to_string(),
            (PathBuf::from("x.ko"), info("vkms")),
        );
        assert!(
            closure(&["vkms".into()], &index, &builtin, &BTreeSet::new())
                .unwrap_err()
                .contains("cycle")
        );
    }

    #[test]
    fn the_abi_check_compares_the_running_kernels_crcs() {
        let d = tempfile::tempdir().unwrap();
        let ko = d.path().join("uinput.ko");
        let info = format!("name=uinput\0vermagic={VERMAGIC}\0").into_bytes();
        fs::write(
            &ko,
            fake_elf(&[
                (".modinfo", info),
                (
                    "__versions",
                    versions_section(&[
                        ("input_register_device", 0x1111),
                        ("kfree", 0x2222),
                        ("foo_mod_sym", 9),
                    ]),
                ),
            ]),
        )
        .unwrap();
        let exported = symvers(
            "0x00001111\tinput_register_device\tvmlinux\tEXPORT_SYMBOL\t\n0x00002222\tkfree\tvmlinux\tEXPORT_SYMBOL\t\n0x00000009\tfoo_mod_sym\tdrivers/foo\tEXPORT_SYMBOL_GPL\t\n",
        );
        let a = abi_check(std::slice::from_ref(&ko), &exported);
        assert_eq!(
            (a.stock_modules, a.symbols, a.matched, a.vermagic.as_str()),
            (1, 2, 2, VERMAGIC)
        );
        assert!(a.mismatched.is_empty());
        let mut changed = exported.clone();
        changed.insert("kfree".into(), (0x3333, "vmlinux".into()));
        let a = abi_check(&[ko], &changed);
        assert_eq!(
            a.mismatched,
            ["kfree: running 0x00002222, build 0x00003333"]
        );
    }

    fn cfg() -> Config {
        let text = include_str!("../../../../usr/share/mios/mios.toml");
        let data: Value = toml::from_str(text).unwrap();
        Config::from_ssot(&data)
            .unwrap()
            .expect("[wsl2.kernel] declared")
    }

    #[test]
    fn the_vendor_table_builds_vkms_as_modules_on_the_wsl_toolchain() {
        let c = cfg();
        assert_eq!(c.mode, Mode::Modules);
        assert_eq!(c.kms, "vkms");
        assert!(c
            .modules_config
            .iter()
            .any(|f| f.line() == "CONFIG_DRM_VKMS=m"));
        assert!(c
            .kernel_config
            .iter()
            .any(|f| f.line() == "CONFIG_DRM_VKMS=y"));
        assert_eq!(c.load, ["vkms"]);
        let cf = containerfile(&c);
        assert!(
            cf.contains(&format!("FROM {}\n", c.builder_image)) && cf.contains("dwarves"),
            "{cf}"
        );
        assert!(builder_tag(&c).starts_with("localhost/mios-wsl-kernel-builder:"));
        // The kernel mode keeps WSL in the release (systemd-detect-virt) and stops auto-versioning.
        let k = fragments(&c, Mode::Kernel);
        assert!(k
            .iter()
            .any(|f| f.symbol == "CONFIG_LOCALVERSION" && f.value.contains("WSL")));
        assert!(k
            .iter()
            .any(|f| f.line() == "# CONFIG_LOCALVERSION_AUTO is not set"));
    }

    #[test]
    fn the_udev_rule_names_only_the_vkms_card() {
        let rule = udev_rule(&cfg());
        let line = rule.lines().find(|l| !l.starts_with('#')).unwrap();
        assert_eq!(
            line,
            "SUBSYSTEM==\"drm\", KERNEL==\"card[0-9]*\", KERNELS==\"vkms\", SYMLINK+=\"dri/igpu\""
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_and_load_plan_from_the_stage_without_touching_the_host() {
        let c = cfg();
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        let proc_ = d.path().join("proc");
        let sys = d.path().join("sys");
        fs::create_dir_all(proc_.join("sys/kernel")).unwrap();
        fs::write(
            proc_.join("sys/kernel/osrelease"),
            "6.18.58.1-microsoft-standard-WSL2\n",
        )
        .unwrap();
        fs::create_dir_all(sys.join("class/drm")).unwrap();
        let work = d.path().join("work");
        let stage = work.join("stage/modules/6.18.58.1-microsoft-standard-WSL2");
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("vkms.ko"), b"ko").unwrap();
        let man = Manifest {
            object: Manifest::OBJECT.into(),
            mode: Mode::Modules,
            release: "6.18.58.1-microsoft-standard-WSL2".into(),
            tag: "linux-msft-wsl-6.18.58.1".into(),
            source_commit: "c".into(),
            builder_image: "i".into(),
            compiler: "gcc (GCC) 13.2.0".into(),
            config: vec![],
            config_delta: vec![],
            modules: vec![ModuleEntry {
                name: "vkms".into(),
                source: "built".into(),
                file: "vkms.ko".into(),
                sha256: hex(&Sha256::digest(b"ko")),
                vermagic: VERMAGIC.into(),
                depends: vec![],
            }],
            abi: None,
            artifacts: BTreeMap::new(),
        };
        fs::write(stage.join(MANIFEST), serde_json::to_string(&man).unwrap()).unwrap();
        let o = Opts {
            mode: None,
            wait: false,
            jobs: None,
            work_dir: Some(work.clone()),
            release: None,
            remote: false,
            dry_run: false,
            sys: sys.clone(),
            proc_: proc_.clone(),
        };
        // Not WSL yet (no WSL marker in /proc beyond the release): the release itself says WSL.
        let r = install(&c, &root, &o).unwrap();
        let dir = c.store_for(&root, Mode::Modules, "6.18.58.1-microsoft-standard-WSL2");
        assert_eq!(fs::read(dir.join("vkms.ko")).unwrap(), b"ko");
        assert_eq!(
            r["next"][0],
            format!("sudo systemctl start {}", c.load_unit)
        );
        // A stage whose file changed after the build is refused.
        fs::write(stage.join("vkms.ko"), b"evil").unwrap();
        assert!(install(&c, &root, &o).unwrap_err().0.contains("sha256"));
        fs::write(stage.join("vkms.ko"), b"ko").unwrap();
        let dry = Opts { dry_run: true, ..o };
        let plan = load(&c, &root, &dry).unwrap();
        let cmds = plan["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0][0], "insmod");
        assert!(cmds[0][1].as_str().unwrap().ends_with("/vkms.ko"));
        assert!(plan["rule"].as_str().unwrap().contains("KERNELS==\"vkms\""));
        // Already in the kernel: only the alias rule, no insmod.
        fs::create_dir_all(sys.join("module/vkms")).unwrap();
        let plan = load(&c, &root, &dry).unwrap();
        assert!(plan["commands"].as_array().unwrap().is_empty());
        let rm = remove(&c, &root, &dry).unwrap();
        assert_eq!(rm["commands"][0], serde_json::json!(["rmmod", "vkms"]));
    }
}
