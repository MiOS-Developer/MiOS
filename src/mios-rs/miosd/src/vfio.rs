// AI-hint: `miosd vfio [config|check|toggle]` -- native port of vfio-check.sh, vfio-toggle.sh and the modprobe core of vfio-config.sh (task_1681).
// AI-related: usr/libexec/mios/vfio-check.sh, usr/libexec/mios/vfio-toggle.sh, usr/libexec/mios/vfio-config.sh
//! VFIO / IOMMU reporting and passthrough-id configuration.
//!
//! `check` reproduces the legacy report byte for byte (including its quirks:
//! the "enabled groups)" line and the doubled `0` in the short form when no
//! device is bound). Every path is resolved under `--root` so the report can
//! be golden-tested against a `/sys` fixture.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const VFIO_MODULES: [&str; 4] = ["vfio", "vfio_iommu_type1", "vfio_pci", "vfio_virqfd"];
const CONF_REL: &str = "etc/modprobe.d/vfio.conf";
const SCRIPT_CONFIG: &str = "/usr/libexec/mios/vfio-config.sh";

fn under(root: &Path, rel: &str) -> PathBuf {
    root.join(rel.trim_start_matches('/'))
}

/// Pull the `ids=` value out of every `options vfio-pci ids=...` line.
fn option_lines(conf: &str) -> Vec<String> {
    conf.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("options")?;
            if !rest.starts_with(|c: char| c.is_whitespace()) {
                return None;
            }
            let rest = rest.trim_start().strip_prefix("vfio-pci")?;
            if !rest.starts_with(|c: char| c.is_whitespace()) {
                return None;
            }
            let rest = rest.trim_start();
            rest.starts_with("ids=").then(|| line.to_string())
        })
        .collect()
}

/// `sed -E 's/.*ids=([^ ]+).*/\1/'` on one line (greedy prefix: the last `ids=`).
fn ids_of(line: &str) -> String {
    match line.rfind("ids=") {
        Some(i) => line[i + 4..].split(' ').next().unwrap_or("").to_string(),
        None => line.to_string(),
    }
}

fn is_bdf_prefix(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() >= 5
        && b[4] == b':'
        && b[..4]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

pub struct State {
    pub iommu_ok: bool,
    pub modules: Vec<String>,
    pub ids: Vec<String>,
    pub bound: Vec<String>,
}

pub fn gather(root: &Path) -> State {
    let iommu_ok = fs::read_dir(under(root, "sys/kernel/iommu_groups"))
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    let loaded: Vec<String> = fs::read_to_string(under(root, "proc/modules"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().next().map(str::to_string))
        .collect();
    let modules = VFIO_MODULES
        .iter()
        .filter(|m| loaded.iter().any(|l| l == *m))
        .map(|m| m.to_string())
        .collect();
    let mut ids = Vec::new();
    if let Ok(conf) = fs::read_to_string(under(root, CONF_REL)) {
        for line in option_lines(&conf) {
            ids.extend(
                ids_of(&line)
                    .replace(',', " ")
                    .split_whitespace()
                    .map(str::to_string),
            );
        }
    }
    let mut bound: Vec<String> = fs::read_dir(under(root, "sys/bus/pci/drivers/vfio-pci"))
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_type().map(|t| t.is_symlink()).unwrap_or(false))
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| is_bdf_prefix(n))
                .collect()
        })
        .unwrap_or_default();
    bound.sort();
    State {
        iommu_ok,
        modules,
        ids,
        bound,
    }
}

fn lspci_line(root: &Path, bdf: &str) -> String {
    if root == Path::new("/") {
        if let Ok(out) = std::process::Command::new("lspci")
            .args(["-nns", bdf])
            .output()
        {
            if out.status.success() {
                return String::from_utf8_lossy(&out.stdout).into_owned();
            }
        }
    }
    format!("    {bdf}\n")
}

/// The full or `--short` report as the legacy script printed it.
pub fn report(root: &Path, short: bool) -> String {
    let s = gather(root);
    if short {
        return if s.iommu_ok && !s.modules.is_empty() {
            let count = s.bound.len();
            // `grep -c . || echo 0` printed "0" twice when nothing was bound.
            let n = if count == 0 {
                "0\n0".to_string()
            } else {
                count.to_string()
            };
            format!(
                "VFIO: ready (IOMMU on, {} modules loaded, {} device(s) bound)\n",
                s.modules.len(),
                n
            )
        } else {
            "VFIO: NOT ready\n".to_string()
        };
    }
    let mut o = String::from("==> IOMMU\n");
    o.push_str(if s.iommu_ok {
        "    enabled groups)\n"
    } else {
        "    NOT enabled\n"
    });
    o.push_str("\n==> VFIO kernel modules\n");
    if s.modules.is_empty() {
        o.push_str("    none loaded\n");
    }
    for m in &s.modules {
        o.push_str(&format!("    {m}\n"));
    }
    o.push_str("\n==> Configured passthrough IDs\n");
    if s.ids.is_empty() {
        o.push('\n');
    }
    for id in &s.ids {
        o.push_str(&format!("    {id}\n"));
    }
    o.push_str("\n==> Currently bound to vfio-pci\n");
    if s.bound.is_empty() {
        o.push('\n');
    }
    for b in &s.bound {
        o.push_str(&lspci_line(root, b));
    }
    o
}

pub fn valid_id(id: &str) -> bool {
    let p: Vec<&str> = id.split(':').collect();
    p.len() == 2
        && p.iter()
            .all(|h| h.len() == 4 && h.bytes().all(|c| c.is_ascii_hexdigit()))
}

const SOFTDEP_ADD: &str =
    "softdep nvidia pre: vfio-pci\nsoftdep amdgpu pre: vfio-pci\nsoftdep i915   pre: vfio-pci\n";

/// `toggle --add`: returns the new file text.
pub fn add_id(existing_file: Option<&str>, id: &str) -> String {
    if let Some(text) = existing_file {
        let lines = option_lines(text);
        if let Some(first) = lines.first() {
            let mut ids = ids_of(first);
            if !ids.contains(id) {
                ids = format!("{ids},{id}");
            }
            let new_line = format!("options vfio-pci ids={ids}");
            // sed -i rewrote every matching line to the single merged one.
            let mut out: Vec<String> = text
                .lines()
                .map(|l| {
                    if lines.iter().any(|m| m == l) {
                        new_line.clone()
                    } else {
                        l.to_string()
                    }
                })
                .collect();
            if text.ends_with('\n') || out.is_empty() {
                out.push(String::new());
            }
            return out.join("\n");
        }
    }
    let mut out = existing_file.unwrap_or("").to_string();
    out.push_str(&format!("options vfio-pci ids={id}\n{SOFTDEP_ADD}"));
    out
}

/// The modprobe file `vfio-config.sh` configure_modprobe() wrote.
pub fn modprobe_conf(ids: &[String], drivers: &[String]) -> String {
    let has = |pats: &[&str]| drivers.iter().any(|d| pats.iter().any(|p| d.contains(p)));
    let mut o = format!("\noptions vfio-pci ids={}\n\n", ids.join(","));
    if has(&["nvidia"]) {
        o.push_str("softdep nvidia pre: vfio-pci\nsoftdep nvidia_drm pre: vfio-pci\nsoftdep nvidia_modeset pre: vfio-pci\nsoftdep nvidia_uvm pre: vfio-pci\nsoftdep nouveau pre: vfio-pci\n\n");
    }
    if has(&["amdgpu", "radeon"]) {
        o.push_str("softdep amdgpu pre: vfio-pci\nsoftdep radeon pre: vfio-pci\n\n");
    }
    if has(&["i915", "xe"]) {
        o.push_str("softdep i915 pre: vfio-pci\nsoftdep xe pre: vfio-pci\n\n");
    }
    o.push('\n');
    o
}

fn write_conf(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, text)
}

fn run_script(script: &str, args: &[String]) -> i32 {
    match std::process::Command::new(script).args(args).status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            eprintln!("[miosd] vfio: {script}: {e}");
            1
        }
    }
}

fn effective_uid_is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

pub fn run_check(root: &Path, args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("--help") | Some("-h") => {
            println!("mios-vfio-check -- read-only VFIO state report. Shows IOMMU support\nmios-vfio-check, mios-vfio-toggle");
            0
        }
        Some("--short") => {
            print!("{}", report(root, true));
            0
        }
        _ => {
            print!("{}", report(root, false));
            0
        }
    }
}

pub fn run_toggle(root: &Path, args: &[String]) -> i32 {
    let conf = under(root, CONF_REL);
    let flag = args.first().map(String::as_str).unwrap_or("");
    match flag {
        "--help" | "-h" => {
            println!("mios-vfio-toggle -- enable or disable PCIe passthrough via vfio-pci.\nUsage: toggle [--status | --remove | --add VID:PID]");
            return 0;
        }
        "--status" => return run_check(root, &[]),
        _ => {}
    }
    if root == Path::new("/") && !effective_uid_is_root() {
        let me = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/miosd"));
        let mut c = std::process::Command::new("sudo");
        c.arg("-E").arg(me).args(["vfio", "toggle"]).args(args);
        return c.status().ok().and_then(|s| s.code()).unwrap_or(1);
    }
    match flag {
        "--remove" => {
            if conf.is_file() {
                if let Err(e) = write_conf(&conf, "") {
                    eprintln!("[miosd] vfio: {}: {e}", conf.display());
                    return 1;
                }
                println!("[mios-vfio-toggle] cleared /{CONF_REL}");
            }
            println!("[mios-vfio-toggle] reboot to release vfio-pci bindings");
            0
        }
        "--add" => {
            let id = args.get(1).map(String::as_str).unwrap_or("");
            if !valid_id(id) {
                eprintln!("Mios-vfio-toggle");
                return 2;
            }
            let existing = fs::read_to_string(&conf).ok();
            if let Err(e) = write_conf(&conf, &add_id(existing.as_deref(), id)) {
                eprintln!("[miosd] vfio: {}: {e}", conf.display());
                return 1;
            }
            println!("[mios-vfio-toggle] added {id} to /{CONF_REL}");
            println!("[mios-vfio-toggle] reboot to bind");
            0
        }
        "" => run_config(root, &[]),
        other => {
            eprintln!("Mios-vfio-toggle: unknown flag '{other}'");
            2
        }
    }
}

/// `config --ids A,B [--drivers d1,d2]` writes the modprobe file natively (with a
/// timestamped backup); with no `--ids` the interactive bootloader/initramfs
/// flow of vfio-config.sh runs.
pub fn run_config(root: &Path, args: &[String]) -> i32 {
    let mut ids: Vec<String> = Vec::new();
    let mut drivers: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let list = |v: Option<&String>| -> Vec<String> {
            v.map(|s| {
                s.split(',')
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
        };
        match a.as_str() {
            "--ids" => ids = list(it.next()),
            "--drivers" => drivers = list(it.next()),
            _ => {}
        }
    }
    if ids.is_empty() {
        return run_script(SCRIPT_CONFIG, args);
    }
    if let Some(bad) = ids.iter().find(|i| !valid_id(i)) {
        eprintln!("[ERR] invalid vendor:device id '{bad}'");
        return 2;
    }
    if root == Path::new("/") && !effective_uid_is_root() {
        eprintln!("[ERR] This script must be run as root");
        return 1;
    }
    let conf = under(root, CONF_REL);
    if conf.is_file() {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let backup = PathBuf::from(format!("{}.backup-{stamp}", conf.display()));
        if fs::copy(&conf, &backup).is_ok() {
            println!("[INFO] Backed up existing config to {}", backup.display());
        }
    }
    if let Err(e) = write_conf(&conf, &modprobe_conf(&ids, &drivers)) {
        eprintln!("[ERR] {}: {e}", conf.display());
        return 1;
    }
    println!("[[OK]] Created /{CONF_REL}");
    let _ = std::io::stdout().flush();
    0
}

/// Entry point: `miosd vfio <config|check|toggle> [args...]`.
pub fn run(root: &Path, sub: &str, args: &[String]) -> i32 {
    match sub {
        "check" => run_check(root, args),
        "toggle" => run_toggle(root, args),
        "config" => run_config(root, args),
        other => {
            eprintln!("[miosd] vfio: unknown subcommand '{other}' (config|check|toggle)");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_merges_and_validates() {
        assert!(valid_id("10de:1b80") && !valid_id("10de:1b8") && !valid_id("zzzz:0000"));
        let t = add_id(Some("options vfio-pci ids=10de:1b80\n"), "10de:10f0");
        assert_eq!(t, "options vfio-pci ids=10de:1b80,10de:10f0\n");
        assert_eq!(add_id(Some(&t), "10de:10f0"), t);
    }
}
