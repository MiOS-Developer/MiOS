// AI-hint: miosd tune: Rust port of usr/libexec/mios/tune-performance.sh's mutation set. `--dry-run` prints one `PLAN ...` line per mutation (identical to the script's own --dry-run); `--apply` performs them as explicit, error-checked writes and exits non-zero if any fails. Parameters come from [tune] in the layered mios.toml; flags override.
// AI-related: usr/libexec/mios/tune-performance.sh, usr/share/mios/mios.toml, src/mios-rs/mios-tests/src/units_and_boot/performance.rs
// AI-functions: run, plan, expand_cpus, apply, load_params

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Params {
    pub isolated: Vec<u32>,
    pub host: Vec<u32>,
    pub method: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Cmdline {
        file: PathBuf,
        kind: &'static str,
        params: String,
    },
    SystemConf {
        file: PathBuf,
        cpus: String,
    },
    Hook {
        file: PathBuf,
    },
    Helper {
        file: PathBuf,
    },
    Exec(String),
    Affinity(String),
    Manual(String),
}

/// "8-15,24" -> [8..15, 24]; rejects empty parts, reversed ranges and non-numbers.
pub fn expand_cpus(spec: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let num = |s: &str| {
            s.parse::<u32>()
                .map_err(|_| format!("bad cpu list '{spec}'"))
        };
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (num(a)?, num(b)?);
                if a > b {
                    return Err(format!("reversed range '{part}'"));
                }
                out.extend(a..=b);
            }
            None => out.push(num(part)?),
        }
    }
    if out.is_empty() {
        return Err("empty cpu list".into());
    }
    Ok(out)
}

fn join(v: &[u32], sep: &str) -> String {
    v.iter().map(u32::to_string).collect::<Vec<_>>().join(sep)
}

fn under(root: &Path, abs: &str) -> PathBuf {
    root.join(abs.trim_start_matches('/'))
}

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// [tune] from the vendor then host layer under root (later wins).
pub fn load_params(root: &Path) -> toml::Table {
    let mut merged = toml::Table::new();
    for rel in ["usr/share/mios/mios.toml", "etc/mios/mios.toml"] {
        if let Ok(text) = fs::read_to_string(root.join(rel)) {
            if let Ok(doc) = text.parse::<toml::Table>() {
                if let Some(t) = doc.get("tune").and_then(|v| v.as_table()) {
                    for (k, v) in t {
                        if v.as_str() != Some("") {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
    }
    merged
}

pub fn resolve(
    root: &Path,
    isolated: Option<&str>,
    host: Option<&str>,
    method: Option<&str>,
) -> Result<Params, String> {
    let t = load_params(root);
    let pick = |flag: Option<&str>, key: &str| -> Option<String> {
        flag.map(str::to_string)
            .or_else(|| t.get(key).and_then(|v| v.as_str()).map(str::to_string))
    };
    let isolated = expand_cpus(
        &pick(isolated, "isolated_cpus")
            .ok_or("no isolated cpus: set [tune].isolated_cpus or --isolated")?,
    )?;
    let host = expand_cpus(
        &pick(host, "host_cpus").ok_or("no host cpus: set [tune].host_cpus or --host")?,
    )?;
    if isolated.iter().any(|c| host.contains(c)) {
        return Err("isolated and host cpu sets overlap".into());
    }
    let method = pick(method, "method").unwrap_or_else(|| "both".into());
    if !["isolcpus", "affinity", "both"].contains(&method.as_str()) {
        return Err(format!(
            "unknown method '{method}' (isolcpus|affinity|both)"
        ));
    }
    Ok(Params {
        isolated,
        host,
        method,
    })
}

pub fn plan(root: &Path, p: &Params) -> Vec<Step> {
    let mut steps = Vec::new();
    let iso = join(&p.isolated, ",");
    let host_sp = join(&p.host, " ");
    if p.method != "affinity" {
        let params = format!("isolcpus={iso} nohz_full={iso} rcu_nocbs={iso}");
        let entries_dir = under(root, "/boot/loader/entries");
        let grub = under(root, "/etc/default/grub");
        if entries_dir.is_dir() && on_path("bootctl") {
            let mut e: Vec<PathBuf> = fs::read_dir(&entries_dir)
                .map(|d| d.flatten().map(|x| x.path()).collect())
                .unwrap_or_default();
            e.retain(|f| {
                let n = f
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                n.ends_with(".conf") && !n.contains("backup")
            });
            e.sort();
            for f in e {
                steps.push(Step::Cmdline {
                    file: f,
                    kind: "systemd-boot",
                    params: params.clone(),
                });
            }
            steps.push(Step::Exec("bootctl update".into()));
        } else if grub.is_file() {
            steps.push(Step::Cmdline {
                file: grub,
                kind: "grub",
                params: params.clone(),
            });
            if on_path("grub-mkconfig") {
                steps.push(Step::Exec("grub-mkconfig -o /boot/grub/grub.cfg".into()));
            } else if on_path("grub2-mkconfig") {
                steps.push(Step::Exec("grub2-mkconfig -o /boot/grub2/grub.cfg".into()));
            }
        } else {
            steps.push(Step::Manual(params));
        }
    }
    if p.method != "isolcpus" {
        steps.push(Step::SystemConf {
            file: under(root, "/etc/systemd/system.conf"),
            cpus: host_sp.clone(),
        });
        steps.push(Step::Exec("systemctl daemon-reexec".into()));
        steps.push(Step::Affinity(host_sp));
    }
    steps.push(Step::Hook {
        file: under(root, "/etc/libvirt/hooks/qemu"),
    });
    for n in ["cpu-topology", "cpu-isolate", "cpu-verify"] {
        steps.push(Step::Helper {
            file: under(root, &format!("/usr/local/bin/{n}")),
        });
    }
    steps
}

pub fn render(root: &Path, steps: &[Step]) -> Vec<String> {
    let rel = |f: &Path| format!("/{}", f.strip_prefix(root).unwrap_or(f).display());
    steps
        .iter()
        .map(|s| match s {
            Step::Cmdline { file, kind, params } => {
                format!("PLAN cmdline {kind} {} {params}", rel(file))
            }
            Step::SystemConf { file, cpus } => {
                format!("PLAN file {} CPUAffinity={cpus}", rel(file))
            }
            Step::Hook { file } => format!("PLAN file {} mode=0755", rel(file)),
            Step::Helper { file } => format!("PLAN file {} mode=0755", rel(file)),
            Step::Exec(c) => format!("PLAN exec {c}"),
            Step::Affinity(c) => format!("PLAN affinity all-processes {c}"),
            Step::Manual(p) => format!("PLAN manual-cmdline {p}"),
        })
        .collect()
}

fn strip_params(line: &str) -> String {
    line.split(' ')
        .filter(|w| {
            !["isolcpus=", "nohz_full=", "rcu_nocbs="]
                .iter()
                .any(|k| w.starts_with(k))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Rewrite one cmdline-bearing file: drop the old isolation keys, append the new ones; backup first.
pub fn edit_cmdline(file: &Path, kind: &str, params: &str, suffix: &str) -> Result<(), String> {
    let text = fs::read_to_string(file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let backup = PathBuf::from(format!("{}{suffix}", file.display()));
    fs::write(&backup, &text).map_err(|e| format!("backup {}: {e}", backup.display()))?;
    let mut out = String::new();
    for line in text.lines() {
        let l = if kind == "grub" && line.trim_start().starts_with("GRUB_CMDLINE_LINUX_DEFAULT") {
            let body = strip_params(line.trim_end().trim_end_matches('"'))
                .trim_end()
                .to_string();
            format!("{body} {params}\"")
        } else if kind == "systemd-boot" && line.starts_with("options ") {
            format!("{} {params}", strip_params(line).trim_end())
        } else {
            line.to_string()
        };
        out.push_str(&l);
        out.push('\n');
    }
    fs::write(file, out).map_err(|e| format!("write {}: {e}", file.display()))
}

pub fn edit_system_conf(file: &Path, cpus: &str, suffix: &str) -> Result<(), String> {
    let text = fs::read_to_string(file).map_err(|e| format!("read {}: {e}", file.display()))?;
    let backup = PathBuf::from(format!("{}{suffix}", file.display()));
    fs::write(&backup, &text).map_err(|e| format!("backup {}: {e}", backup.display()))?;
    let want = format!("CPUAffinity={cpus}");
    let mut done = false;
    let mut lines: Vec<String> = text
        .lines()
        .map(|l| {
            if !done && (l.starts_with("CPUAffinity=") || l.starts_with("#CPUAffinity=")) {
                done = true;
                want.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    if !done {
        match lines.iter().position(|l| l.trim() == "[Manager]") {
            Some(i) => lines.insert(i + 1, want),
            None => return Err(format!("{}: no [Manager] section", file.display())),
        }
    }
    fs::write(file, lines.join("\n") + "\n").map_err(|e| format!("write {}: {e}", file.display()))
}

fn write_exec(file: &Path, body: &str) -> Result<(), String> {
    if let Some(d) = file.parent() {
        fs::create_dir_all(d).map_err(|e| format!("mkdir {}: {e}", d.display()))?;
    }
    fs::write(file, body).map_err(|e| format!("write {}: {e}", file.display()))?;
    fs::set_permissions(file, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod {}: {e}", file.display()))
}

fn hook_body(iso: &str, host: &str) -> String {
    format!("#!/bin/bash\nGUEST_NAME=\"$1\"\nSTATE_NAME=\"$3\"\nISOLATED_CPUS=\"{iso}\"\nHOST_CPUS=\"{host}\"\ncase \"$STATE_NAME\" in\n    prepare/begin)\n        echo \"Moving host processes to CPUs: $HOST_CPUS\"\n        for pid in $(ps -eo pid=); do taskset -cp $HOST_CPUS $pid 2>/dev/null || true; done\n        ;;\n    release/end)\n        echo \"VM $GUEST_NAME stopped - restoring CPU affinity\"\n        ;;\nesac\nexit 0\n")
}

fn helper_body(name: &str, iso: &str, host: &str) -> String {
    match name {
        "cpu-topology" => "#!/bin/bash\necho \"CPU Topology:\"\nlscpu --extended\necho \"\"\necho \"NUMA Nodes:\"\nnumactl --hardware\necho \"\"\necho \"Current CPU Affinity:\"\ntaskset -cp $$\n".into(),
        "cpu-isolate" => format!("#!/bin/bash\nHOST_CPUS=\"{host}\"\nmove() {{ ok=0; bad=0; for pid in $(ps -eo pid --no-headers); do if taskset -cp \"$1\" \"$pid\" >/dev/null 2>&1; then ok=$((ok+1)); else bad=$((bad+1)); fi; done; echo \"[OK] $ok processes set to $1 ($bad skipped)\"; }}\ncase \"$1\" in\n    on) move \"$HOST_CPUS\" ;;\n    off) move \"0-$(($(nproc) - 1))\" ;;\n    status)\n        grep -o \"isolcpus=[^ ]*\" /proc/cmdline || echo \"No isolcpus parameter\"\n        grep \"^CPUAffinity=\" /etc/systemd/system.conf 2>/dev/null || echo \"CPUAffinity not configured\"\n        taskset -cp $$ ;;\n    *) echo \"Usage: cpu-isolate {{on|off|status}}\"; exit 1 ;;\nesac\n"),
        _ => format!("#!/bin/bash\necho \"CPU Isolation Verification\"\ngrep -o \"isolcpus=[^ ]*\\|nohz_full=[^ ]*\\|rcu_nocbs=[^ ]*\" /proc/cmdline\necho \"Isolated CPUs: {iso}\"\necho \"Host CPUs: {host}\"\ngrep \"^CPUAffinity=\" /etc/systemd/system.conf 2>/dev/null || echo \"CPUAffinity not configured\"\ntaskset -cp 1\n"),
    }
}

fn pin_all(cpus: &[u32]) -> (usize, usize) {
    let (mut ok, mut bad) = (0, 0);
    let Ok(rd) = fs::read_dir("/proc") else {
        return (0, 0);
    };
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<libc::pid_t>() else {
            continue;
        };
        let rc = unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            for c in cpus {
                libc::CPU_SET(*c as usize, &mut set);
            }
            libc::sched_setaffinity(pid, std::mem::size_of::<libc::cpu_set_t>(), &set)
        };
        if rc == 0 {
            ok += 1
        } else {
            bad += 1
        }
    }
    (ok, bad)
}

/// Perform every step; returns the failures (empty = success).
pub fn apply(root: &Path, p: &Params, steps: &[Step], suffix: &str) -> Vec<String> {
    let mut errs = Vec::new();
    let (iso, host) = (join(&p.isolated, ","), join(&p.host, ","));
    for s in steps {
        let r: Result<(), String> = match s {
            Step::Cmdline { file, kind, params } => edit_cmdline(file, kind, params, suffix),
            Step::SystemConf { file, cpus } => edit_system_conf(file, cpus, suffix),
            Step::Hook { file } => write_exec(file, &hook_body(&iso, &host)),
            Step::Helper { file } => {
                let n = file
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                write_exec(file, &helper_body(&n, &iso, &host))
            }
            Step::Exec(c) => {
                let mut w = c.split(' ');
                match Command::new(w.next().unwrap_or_default()).args(w).status() {
                    Ok(st) if st.success() => Ok(()),
                    Ok(st) => Err(format!("{c}: {st}")),
                    Err(e) => Err(format!("{c}: {e}")),
                }
            }
            Step::Affinity(_) if root != Path::new("/") => Ok(()),
            Step::Affinity(_) => {
                let (ok, bad) = pin_all(&p.host);
                eprintln!(
                    "[tune] moved {ok} processes ({bad} refused, expected for kernel threads)"
                );
                Ok(())
            }
            Step::Manual(params) => {
                eprintln!("[tune] no bootloader found; add to the kernel command line: {params}");
                Ok(())
            }
        };
        if let Err(e) = r {
            errs.push(e);
        }
    }
    errs
}

pub fn run(
    root: &Path,
    isolated: Option<&str>,
    host: Option<&str>,
    method: Option<&str>,
    dry_run: bool,
) -> Result<i32, String> {
    let p = resolve(root, isolated, host, method)?;
    let steps = plan(root, &p);
    if dry_run {
        for l in render(root, &steps) {
            println!("{l}");
        }
        return Ok(0);
    }
    if root == Path::new("/") && unsafe { libc::geteuid() } != 0 {
        return Err("apply must run as root".into());
    }
    let suffix = format!(".backup-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    let errs = apply(root, &p, &steps, &suffix);
    for l in render(root, &steps) {
        println!("{l}");
    }
    for e in &errs {
        eprintln!("[tune] FAILED: {e}");
    }
    Ok(if errs.is_empty() { 0 } else { 1 })
}
