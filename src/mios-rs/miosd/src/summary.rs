// AI-hint: `miosd summary`: colorized one-screen system overview (CPU, memory, GPU, IOMMU, KVM, security, network, readiness). Port of usr/libexec/mios/system-summary.sh (task 1683); /proc and /sys are read natively, lspci/df/lsblk/ip only where no file exposes the data.
// AI-related: usr/libexec/mios/system-summary.sh, src/mios-rs/miosd/src/env.rs, src/mios-rs/miosd/src/cli.rs

use std::path::Path;
use std::process::Command;

const RED: &str = "\x1b[0;31m";
const GREEN: &str = "\x1b[0;32m";
const YELLOW: &str = "\x1b[1;33m";
const CYAN: &str = "\x1b[0;36m";
const BOLD: &str = "\x1b[1m";
const NC: &str = "\x1b[0m";
const OK: &str = "\x1b[0;32m[ok]\x1b[0m";
const BAD: &str = "\x1b[0;31m[x]\x1b[0m";
const WARN: &str = "\x1b[1;33m[!]\x1b[0m";

#[derive(Default, Debug, Clone)]
pub struct Facts {
    pub host: String,
    pub distro: String,
    pub kernel: String,
    pub uptime: String,
    pub cpu_model: String,
    pub cores: usize,
    pub threads: usize,
    pub virt: Option<String>,
    pub mem: [String; 3],
    pub gpus: Vec<String>,
    pub gpu_isolated: usize,
    pub nvidia: bool,
    pub root_df: Option<[String; 4]>,
    pub disks: usize,
    pub iommu_groups: Option<usize>,
    pub kvm: bool,
    pub uefi: bool,
    pub tpm: bool,
    pub secboot: Option<bool>,
    pub ifaces: usize,
    pub nets: Vec<(String, String, String)>,
}

fn line(label: &str, v: &str) -> String {
    format!("{BOLD}{label}{NC} {v}\n")
}

fn header(t: &str) -> String {
    format!("\n{BOLD}{CYAN}▶ {t}{NC}\n{CYAN}{}{NC}\n", "─".repeat(60))
}

pub fn render(f: &Facts) -> String {
    let mut o = String::new();
    o.push_str(&format!("{BOLD}{CYAN}\n╔══════════════════════════════════════════════════════════╗\n║           QUICK SYSTEM SUMMARY - MiOS-Build                ║\n╚══════════════════════════════════════════════════════════╝\n{NC}\n\n"));
    o.push_str(&header("SYSTEM"));
    o.push_str(&line("Host:", &format!("    {}", f.host)));
    o.push_str(&line("Distro:", &format!("  {}", f.distro)));
    o.push_str(&line("Kernel:", &format!("  {}", f.kernel)));
    o.push_str(&line("Uptime:", &format!("  {}", f.uptime)));
    o.push_str(&header("CPU"));
    o.push_str(&line("Model:", &format!("   {}", f.cpu_model)));
    o.push_str(&line(
        "Cores:",
        &format!("   {} physical, {} threads", f.cores, f.threads),
    ));
    match &f.virt {
        Some(v) => o.push_str(&line("Virt:", &format!("    {OK} Enabled ({v})"))),
        None => o.push_str(&line("Virt:", &format!("    {BAD} Not detected"))),
    }
    o.push_str(&header("MEMORY"));
    o.push_str(&line("Total:", &format!("   {}", f.mem[0])));
    o.push_str(&line("Used:", &format!("    {}", f.mem[1])));
    o.push_str(&line("Avail:", &format!("   {}", f.mem[2])));
    o.push_str(&header("GRAPHICS"));
    if f.gpus.is_empty() {
        o.push_str(&line("GPU:", "     No discrete GPU detected"));
    } else {
        for g in &f.gpus {
            o.push_str(&line("GPU:", &format!("     {g}")));
        }
        if f.nvidia {
            o.push_str(&line("NVIDIA:", &format!("  {OK} Driver loaded")));
        }
    }
    o.push_str(&header("STORAGE"));
    if let Some([t, u, a, p]) = &f.root_df {
        o.push_str(&line(
            "Root:",
            &format!("    {t} total, {u} used, {a} free ({p})"),
        ));
    }
    o.push_str(&line("Disks:", &format!("   {} detected", f.disks)));
    o.push_str(&header("VIRTUALIZATION"));
    match f.iommu_groups {
        Some(n) => {
            o.push_str(&line("IOMMU:", &format!("   {OK} Enabled ({n} groups)")));
            if !f.gpus.is_empty() {
                o.push_str(&line("GPU Grp:", " Checking isolation..."));
                if f.gpu_isolated > 0 {
                    o.push_str(&format!(
                        "          {OK} {} GPU(s) in isolated group(s)\n",
                        f.gpu_isolated
                    ));
                } else {
                    o.push_str(&format!("          {WARN} GPUs share IOMMU groups\n"));
                }
            }
        }
        None => o.push_str(&line("IOMMU:", &format!("   {BAD} Not available"))),
    }
    o.push_str(&line(
        "KVM:",
        &format!(
            "     {}",
            if f.kvm {
                format!("{OK} Available")
            } else {
                format!("{BAD} Not available")
            }
        ),
    ));
    o.push_str(&header("SECURITY"));
    o.push_str(&line(
        "Boot:",
        &format!(
            "    {}",
            if f.uefi {
                format!("{OK} UEFI")
            } else {
                format!("{WARN} Legacy BIOS")
            }
        ),
    ));
    o.push_str(&line(
        "TPM:",
        &format!(
            "     {}",
            if f.tpm {
                format!("{OK} Present (/dev/tpm0)")
            } else {
                format!("{BAD} Not detected")
            }
        ),
    ));
    if let Some(sb) = f.secboot {
        o.push_str(&line(
            "SecBoot:",
            &format!(
                " {}",
                if sb {
                    format!("{OK} Enabled")
                } else {
                    format!("{WARN} Disabled")
                }
            ),
        ));
    }
    o.push_str(&header("NETWORK"));
    o.push_str(&line("Ifaces:", &format!("   {} detected", f.ifaces)));
    for (i, ip, st) in &f.nets {
        if st == "UP" {
            o.push_str(&format!("          {OK} {i}: {ip}\n"));
        } else {
            o.push_str(&format!("          {YELLOW}○{NC} {i}: {st}\n"));
        }
    }
    o.push_str(&header("MiOS-Build READINESS"));
    o.push_str(&format!("\n{BOLD}Critical Components:{NC}\n"));
    let mut ready = true;
    let mut warnings = 0;
    let mut crit = |ok: bool, name: &str, o: &mut String| {
        o.push_str(&format!("  {} {name}\n", if ok { OK } else { BAD }));
        ready &= ok;
    };
    crit(f.virt.is_some(), "CPU Virtualization", &mut o);
    crit(f.iommu_groups.is_some(), "IOMMU Support", &mut o);
    crit(f.kvm, "KVM Available", &mut o);
    if f.gpus.is_empty() {
        o.push_str(&format!("  {WARN} No discrete GPU\n"));
        warnings += 1;
    } else {
        o.push_str(&format!("  {OK} GPU Detected\n"));
    }
    o.push_str(&format!("\n{BOLD}Recommended Components:{NC}\n"));
    if f.uefi {
        o.push_str(&format!("  {OK} UEFI Boot\n"));
    } else {
        o.push_str(&format!("  {WARN} Legacy BIOS (UEFI recommended)\n"));
        warnings += 1;
    }
    if f.tpm {
        o.push_str(&format!("  {OK} TPM 2.0\n"));
    } else {
        o.push_str(&format!("  {WARN} No TPM (needed for Win11)\n"));
        warnings += 1;
    }
    o.push('\n');
    if ready {
        o.push_str(&format!(
            "{GREEN}{BOLD}[ok] System ready for MiOS-Build setup!{NC}\n"
        ));
        if warnings > 0 {
            o.push_str(&format!(
                "{YELLOW}  Note: {warnings} optional component(s) missing{NC}\n"
            ));
        }
    } else {
        o.push_str(&format!(
            "{RED}{BOLD}[x] System not ready - check failed components{NC}\n"
        ));
    }
    o.push_str(&format!("\n{CYAN}Run './system-profiler.sh' for detailed analysis{NC}\n{CYAN}Run './iommu-visualizer.sh' for IOMMU group details{NC}\n\n"));
    o
}

/// `free -h` style: 1024 base, one decimal under 10, IEC suffix.
pub fn human(kib: u64) -> String {
    let mut v = kib as f64 * 1024.0;
    for s in ["B", "Ki", "Mi", "Gi", "Ti"] {
        if v < 1024.0 || s == "Ti" {
            return if v < 10.0 && s != "B" {
                format!("{v:.1}{s}")
            } else {
                format!("{:.0}{s}", v)
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

fn uptime_p(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    let mut p = Vec::new();
    for (n, u) in [(d, "day"), (h, "hour"), (m, "minute")] {
        if n > 0 {
            p.push(format!("{n} {u}{}", if n == 1 { "" } else { "s" }));
        }
    }
    if p.is_empty() {
        p.push("0 minutes".into());
    }
    format!("up {}", p.join(", "))
}

fn cmd(c: &str, a: &[&str]) -> Option<String> {
    let o = Command::new(c).args(a).output().ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

pub fn gather(root: &Path) -> Facts {
    let rd =
        |p: &str| std::fs::read_to_string(root.join(p.trim_start_matches('/'))).unwrap_or_default();
    let cpuinfo = rd("/proc/cpuinfo");
    let meminfo = rd("/proc/meminfo");
    let mk = |k: &str| -> u64 {
        meminfo
            .lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    let (total, avail) = (mk("MemTotal:"), mk("MemAvailable:"));
    let used =
        total.saturating_sub(mk("MemFree:") + mk("Buffers:") + mk("Cached:") + mk("SReclaimable:"));
    let virt = ["vmx", "svm"].iter().find_map(|k| {
        cpuinfo
            .split_whitespace()
            .find(|w| w == k)
            .map(|_| k.to_string())
    });
    let lspci: Vec<String> = cmd("lspci", &[])
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("VGA") || l.contains("3D"))
        .map(String::from)
        .collect();
    let groups_dir = root.join("sys/kernel/iommu_groups");
    let groups = std::fs::read_dir(&groups_dir).ok().map(|d| d.count());
    let mut isolated = 0;
    if groups.is_some() {
        for l in &lspci {
            let addr = l.split_whitespace().next().unwrap_or("");
            let Ok(gs) = std::fs::read_dir(&groups_dir) else {
                continue;
            };
            for g in gs.flatten() {
                let dev = g.path().join("devices");
                if let Ok(ds) = std::fs::read_dir(&dev) {
                    let names: Vec<_> = ds.flatten().collect();
                    if names
                        .iter()
                        .any(|d| d.file_name().to_string_lossy().contains(addr))
                    {
                        if names.len() <= 2 {
                            isolated += 1;
                        }
                        break;
                    }
                }
            }
        }
    }
    let osr = rd("/etc/os-release");
    let distro = osr
        .lines()
        .find(|l| l.starts_with("PRETTY_NAME"))
        .map(|l| {
            l.split_once('=')
                .map_or("", |(_, v)| v)
                .trim_matches('"')
                .to_string()
        })
        .unwrap_or_default();
    let df = cmd("df", &["-h", "/"]).and_then(|s| {
        let w: Vec<String> = s
            .lines()
            .last()?
            .split_whitespace()
            .map(String::from)
            .collect();
        (w.len() >= 5).then(|| [w[1].clone(), w[2].clone(), w[3].clone(), w[4].clone()])
    });
    let ifs: Vec<String> = std::fs::read_dir(root.join("sys/class/net"))
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let nets = cmd("ip", &["-br", "addr", "show"])
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.contains("lo "))
        .filter_map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            (w.len() >= 2).then(|| {
                (
                    w[0].to_string(),
                    w.get(2)
                        .map(|a| a.split('/').next().unwrap_or(""))
                        .unwrap_or("")
                        .to_string(),
                    w[1].to_string(),
                )
            })
        })
        .collect();
    Facts {
        host: rd("/proc/sys/kernel/hostname").trim().into(),
        distro,
        kernel: rd("/proc/sys/kernel/osrelease").trim().into(),
        uptime: uptime_p(
            rd("/proc/uptime")
                .split('.')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
        ),
        cpu_model: cpuinfo
            .lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split_once(':'))
            .map(|x| x.1.trim().to_string())
            .unwrap_or_default(),
        cores: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1),
        threads: cpuinfo
            .lines()
            .filter(|l| l.starts_with("processor"))
            .count(),
        virt,
        mem: [human(total), human(used), human(avail)],
        nvidia: !lspci.is_empty() && cmd("nvidia-smi", &["-L"]).is_some(),
        gpus: lspci
            .iter()
            .map(|l| l.split_once(": ").map(|x| x.1).unwrap_or(l).to_string())
            .collect(),
        gpu_isolated: isolated,
        root_df: df,
        disks: cmd("lsblk", &["-d", "-n", "-o", "TYPE"])
            .map(|s| s.lines().filter(|l| l.trim() == "disk").count())
            .unwrap_or(0),
        iommu_groups: groups,
        kvm: root.join("dev/kvm").exists(),
        uefi: root.join("sys/firmware/efi").is_dir(),
        tpm: root.join("dev/tpm0").exists(),
        secboot: cmd("mokutil", &["--sb-state"]).map(|s| s.contains("SecureBoot enabled")),
        ifaces: ifs.iter().filter(|n| !n.contains("lo")).count(),
        nets,
    }
}

pub fn run() -> i32 {
    print!("{}", render(&gather(Path::new("/"))));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ready_and_not_ready() {
        let mut f = Facts {
            virt: Some("vmx".into()),
            iommu_groups: Some(3),
            kvm: true,
            uefi: true,
            tpm: true,
            ..Default::default()
        };
        assert!(render(&f).contains("System ready"));
        f.kvm = false;
        assert!(render(&f).contains("System not ready"));
    }
    #[test]
    fn human_sizes() {
        assert_eq!(human(1024 * 1024 * 31), "31Gi");
        assert_eq!(human(512), "512Ki");
    }
}
