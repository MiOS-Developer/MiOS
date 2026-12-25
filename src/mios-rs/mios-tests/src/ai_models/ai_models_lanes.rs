// AI-hint: Tests of the inference lanes: the iGPU lane and its Windows script, RPC workers, the CPU node's bounds, the GPU worker armer, the heavy lane's resource guard.
// AI-related: usr/share/mios/mios.toml, usr/share/mios/windows/mios-igpu-server.ps1, usr/libexec/mios/mios-swarm-pack-firstboot, usr/libexec/mios/ai/heavy-resource-guard
use crate::support::*;
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
};
use toml::{Table, Value};

const IGPU_SCRIPT: &str = "usr/share/mios/windows/mios-igpu-server.ps1";
const GUARD: &str = "usr/libexec/mios/ai/heavy-resource-guard";
const ARMER: &str = "usr/libexec/mios/mios-swarm-pack-firstboot";
const GPU: &str = "nvidia.com/gpu=GPU-12345678-1234-1234-1234-123456789abc";

/// The text between two marks, the end mark searched after the start.
fn between<'a>(whole: &'a str, from: &str, to: &str) -> Result<&'a str, String> {
    let start = whole.find(from).ok_or(format!("missing: {from}"))? + from.len();
    let len = whole[start..]
        .find(to)
        .ok_or(format!("missing after {from}: {to}"))?;
    Ok(&whole[start..start + len])
}

/// A change to the settings and what the check says about it.
type Fault = (fn(&mut Table), &'static str);

/// The table at a path, to plant a fault in a copy of the settings.
fn at<'a>(data: &'a mut Table, path: &[&str]) -> &'a mut Table {
    path.iter().fold(data, |here, key| {
        here.get_mut(*key).and_then(Value::as_table_mut).unwrap()
    })
}

/// What keeps the iGPU lane from being a Quadlet inside the VM.
fn igpu_problems(data: &Table) -> Vec<&'static str> {
    let node = data["nodes"].get("local-igpu");
    let mut wrong = Vec::new();
    if node.is_some_and(|node| node.get("host_served").is_some()) {
        wrong.push("served from the Windows host");
    }
    let Some(unit) = data["containers"].get("mios-llm-igpu") else {
        wrong.push("no Quadlet");
        return wrong;
    };
    let read = |table: Option<&Value>, key: &str| {
        let value = table.and_then(|table| table.get(key));
        value.and_then(Value::as_str).unwrap_or_default().to_owned()
    };
    let exec = read(unit.get("Container"), "Exec");
    let port = "${MIOS_PORTS_LLM_IGPU}";
    for (good, why) in [
        (exec.contains(port), "Quadlet not on the lane's port"),
        (exec.contains("Vulkan"), "Quadlet not on Vulkan"),
        (
            !read(unit.get("Container"), "AddDevice").trim().is_empty(),
            "no render device",
        ),
        (
            read(node, "endpoint").contains(port),
            "node not on the lane's port",
        ),
    ] {
        if !good {
            wrong.push(why);
        }
    }
    wrong
}

/// What is wrong with [llamacpp.distributed].
fn rpc_problems(data: &Table) -> Vec<String> {
    let distributed = &data["llamacpp"]["distributed"];
    let workers = distributed.get("rpc_workers").and_then(Value::as_table);
    let Some(workers) = workers.filter(|workers| !workers.is_empty()) else {
        return vec!["no workers".into()];
    };
    let mut wrong = Vec::new();
    for (lane, worker) in workers {
        for (key, table) in [("node", "nodes"), ("port_key", "ports")] {
            let name = worker[key].as_str().unwrap();
            if !name.is_empty() && data[table].get(name).is_none() {
                wrong.push(format!("{lane}: unknown {key}"));
            }
        }
        if !["vulkan", "cuda", "cpu"].contains(&worker["backend"].as_str().unwrap()) {
            wrong.push(format!("{lane}: backend"));
        }
    }
    let vulkan = &distributed["vulkan"];
    if !["disabled", "probe", "enabled"].contains(&vulkan["coopmat_mode"].as_str().unwrap()) {
        wrong.push("coopmat_mode".into());
    }
    let probed = vulkan["probe_extensions"].as_array().unwrap();
    if !probed.contains(&"VK_KHR_cooperative_matrix".into()) {
        wrong.push("probe_extensions".into());
    }
    wrong
}

/// The Quadlet `name` as mios-gen writes it, with this host settings file on top of the shipped ones.
fn quadlet(name: &str, host: &str) -> Result<String, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    write(&dir.path().join("host.toml"), host);
    layered(native("mios-gen"), dir.path())
        .args(["pod-quadlets", "--root"])
        .args([repo()])
        .env("MIOS_POD_OUT", dir.path().join("out"))
        .ok()?;
    Ok(fs::read_to_string(dir.path().join("out").join(name))?)
}

/// `run` with the shipped settings and only `host.toml` of `dir` above them.
fn layered(run: Run, dir: &Path) -> Run {
    run.env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
        .env("MIOS_VENDOR_TOML_D", repo().join("usr/lib/mios/mios.d"))
        .env("MIOS_HOST_TOML", dir.join("host.toml"))
        .env("MIOS_HOST_TOML_D", "/nonexistent/host.d")
        .env("MIOS_USER_TOML", "/dev/null")
        .env("MIOS_USER_TOML_D", "/nonexistent/user.d")
        .env("PYTHONDONTWRITEBYTECODE", "1")
}

/// Runs the armer's arm_worker with stand-ins for systemd and the readiness check, in `dir`.
fn arm(dir: &Path, results: &[(&str, &str)], worker: &str) -> Run {
    const SCRIPT: &str = r#". "$1"; shift
logger(){ :; }
systemctl(){ echo "$*" >> "$DIR/systemctl"; case "$1" in is-active) return "${ACTIVE:-1}";; start) return "${START:-0}";; esac; }
worker_ready(){ echo "$*" >> "$DIR/ready"; return "${READY:-0}"; }
RUNDIR="$DIR/run"; SLOTS="$DIR/${IN:-slots}"; mkdir -p "$RUNDIR"
export MIOS_SERVICES_LLAMACPP_UID="$(id -u)" MIOS_SERVICES_LLAMACPP_GID="$(id -g)"
arm_worker "$@""#;
    let arm = run("bash")
        .args(["-c", SCRIPT, "arm", ARMER])
        .args(worker.split(' '))
        .env("DIR", dir);
    results
        .iter()
        .fold(arm, |arm, (key, value)| arm.env(key, value))
}

/// A Blade that serves local-heavy from `dir`, as tables of its host.toml.
fn blade(dir: &Path) -> Table {
    let models = dir.join("models");
    write(&models.join("nested/brain.gguf"), "GGUFfixture");
    write(&models.join("second.gguf"), "GGUFsecond");
    let dir = dir.display();
    format!(
        r#"
dispatch = {{ gpu_profile = "swarm", vram_budget_mb = 11000 }}
llamacpp = {{ models_dir = "{dir}/models", slot_dir = "{dir}/slots" }}
gpu.cdi.nvidia.device = "{GPU}"
[nodes.local-heavy]
serve = true
gguf = "nested/brain.gguf"
endpoint = "http://localhost:${{MIOS_PORTS_LLM_HEAVY}}/v1"
model = "mios-heavy"
lane = "gpu"
ngl = "all"
ctx = 32768
vram_mb = 8320
blade = "local""#
    )
    .parse()
    .unwrap()
}

/// `blade` with a second node beside local-heavy.
fn two_nodes(dir: &Path) -> Table {
    let mut two = blade(dir);
    let nodes = at(&mut two, &["nodes"]);
    let mut second = nodes["local-heavy"].clone();
    for (key, value) in [
        ("gguf", Value::from("second.gguf")),
        ("endpoint", "http://127.0.0.1:8530/v1".into()),
        ("model", "mios-second".into()),
        ("ctx", 4096.into()),
        ("ngl", 12.into()),
        ("vram_mb", 2048.into()),
    ] {
        second.as_table_mut().unwrap().insert(key.into(), value);
    }
    nodes.insert("second".into(), second);
    two
}

fn plan(host: &Table) -> Run {
    const PLAN: &str =
        r#"echo "$2" > "$HOME/host.toml"; . "$1"; MIOS_HOST_TOML="$HOME/host.toml" plan_workers"#;
    let plan = run("bash").args(["-c", PLAN, "plan", ARMER, &host.to_string()]);
    layered(plan, Path::new("/nonexistent"))
}

/// One run of the heavy lane's resource guard, on readings instead of real probes.
struct Guard<'a> {
    mode: &'a str,
    /// Changes to the shipped settings as TOML; an empty value removes the key.
    vendor: &'a [(&'a str, &'a str)],
    host: &'a str,
    /// Free MiB one after the other; the last one stays. FAIL is a probe that fails.
    win: &'a [&'a str],
    wsl: &'a str,
    vram: &'a str,
    /// Run the configured Windows probe instead of reading `win`.
    probe: bool,
    /// The shipped settings are no TOML.
    broken: bool,
}
const HEALTHY: Guard = Guard {
    mode: "check",
    vendor: &[],
    host: "",
    win: &["4096", "4096", "4096"],
    wsl: "4608",
    vram: "6144",
    probe: false,
    broken: false,
};
const GUARD_SECTION: [&str; 3] = ["wsl2", "dev_vm", "heavy_resource_guard"];

/// What the guard did: its output and the lines it left in each file.
struct Guarded(Done, tempfile::TempDir);
impl Guarded {
    fn file(&self, name: &str) -> String {
        let text = fs::read_to_string(self.1.path().join(name)).unwrap_or_default();
        text.trim_end().replace('\n', " ")
    }
    fn stops(&self) -> usize {
        let stop = "stop --no-block mios-llm-heavy.service";
        self.file("service").matches(stop).count()
    }
    /// It let the lane start or run on.
    fn passed(self) -> Result<Guarded, String> {
        match self.0.code {
            0 => Ok(self),
            _ => Err(format!("{:?}", self.0)),
        }
    }
    /// It held the lane back for this reason, touching no service.
    fn held(self, why: &str) -> Result<Guarded, String> {
        let right = self.0.code == 1 && self.0.out.contains(&format!("HELD: {why}"));
        if right && self.file("service").is_empty() {
            return Ok(self);
        }
        Err(format!("expected HELD: {why}, got {:?}", self.0))
    }
}

fn guard(run_as: &Guard) -> Result<Guarded, Box<dyn std::error::Error>> {
    const SCRIPT: &str = r#". "$DIR/guard"
log() { echo "$*"; }
sleep() { echo "$1" >> "$DIR/sleeps"; }
next() {
    echo x >> "$DIR/$1.asked"
    local value; value=$(head -n "$(wc -l < "$DIR/$1.asked")" "$DIR/$1" | tail -n 1)
    [[ "$value" != FAIL ]] && echo "$value"
}
[[ "$PROBE" == true ]] || win_avail() { next win; }
wsl_avail() { next wsl; }
vram_free() { next vram; }
systemctl() {
    echo "$*" >> "$DIR/service"
    [[ "$1" != is-active ]] || (( $(grep -c is-active "$DIR/service") <= LOOPS ))
}
main "$1""#;
    let dir = tempfile::tempdir()?;
    let mut vendor = Table::new();
    let shipped = setting(&GUARD_SECTION).as_table().unwrap().clone();
    vendor.extend(shipped);
    vendor.insert("windows_probe_python".into(), "/unused/python.exe".into());
    vendor.insert(
        "windows_probe_script".into(),
        r"C:\unused\memory probe.py".into(),
    );
    for (key, value) in run_as.vendor {
        assert!(vendor.remove(*key).is_some(), "no setting {key}");
        if !value.is_empty() {
            vendor.extend(format!("{key} = {value}").parse::<Table>()?);
        }
    }
    let head = format!("[{}]\n", GUARD_SECTION.join("."));
    let resolver = format!(
        "bash {}/tools/lib/native.sh mios-toml-get",
        repo().display()
    );
    let source = text(GUARD).replacen("/usr/bin/mios-toml-get", &resolver, 1);
    assert_ne!(
        source,
        text(GUARD),
        "the guard no longer asks the installed resolver"
    );
    for (name, body) in [
        (
            "vendor.toml",
            match run_as.broken {
                true => "[broken".into(),
                false => format!("{head}{vendor}"),
            },
        ),
        ("host.toml", run_as.host.replace("[guard]\n", &head)),
        ("guard", source),
        ("win", run_as.win.join("\n") + "\n"),
        ("wsl", format!("{}\n", run_as.wsl)),
        ("vram", format!("{}\n", run_as.vram)),
    ] {
        write(&dir.path().join(name), &body);
    }
    let done = layered(run("bash"), dir.path())
        .args(["-c", SCRIPT, "guard", run_as.mode])
        .env("MIOS_VENDOR_TOML", dir.path().join("vendor.toml"))
        .env("MIOS_VENDOR_TOML_D", "/nonexistent/vendor.d")
        .env("DIR", dir.path())
        .env("LOOPS", run_as.win.len().to_string())
        .env("PROBE", run_as.probe.to_string())
        .limit(10)
        .done()?;
    Ok(Guarded(done, dir))
}

/// Skips a guard case on a machine without the programs the guard calls.
fn guard_tools() -> Check {
    if !Path::new("/usr/bin/jq").exists() {
        return skip("needs /usr/bin/jq");
    }
    match native("mios-toml-get")
        .args(["ai.heavy_engine"])
        .done()?
        .code
    {
        127 => skip("mios-toml-get is not built"),
        _ => Ok(()),
    }
}

const CASES: &[Case] = &[
    (
        "the Windows iGPU server answers on this machine only, on the lane's port",
        || {
            let script = text(IGPU_SCRIPT);
            has(script, &["--host 127.0.0.1"])?;
            lacks(script, &["0.0.0.0", "New-NetFirewallRule", "$tsIp"])?;
            let service = text("usr/share/mios/windows/MiOS-iGPU-Server.cfg");
            for (key, expected) in [
                ("Port", setting(&["ports", "llm_igpu"]).to_string()),
                ("ContextSize", "65536".into()),
            ] {
                let default =
                    regex::Regex::new(&format!(r"(?m)^\s*\[int\]\s*\${key}\s*=\s*(\d+)"))?;
                let default = default
                    .captures(script)
                    .ok_or(format!("no default {key}"))?;
                assert_eq!(default[1], expected, "script default {key}");
                has(
                    &format!("{} ", service.trim()),
                    &[&format!(" -{key} {expected} ")],
                )?;
            }
            Ok(())
        },
    ),
    ("it picks the Radeon by name, never an NVIDIA card", || {
        let script = text(IGPU_SCRIPT);
        let lines = regex::Regex::new(between(script, "::Matches($devTxt, '", "')")?)?;
        let hit = between(script, "$hit = [regex]", "Select-Object -First 1")?;
        let wanted = regex::Regex::new(between(hit, "Value -match '", "'")?)?;
        let refused = regex::Regex::new(between(hit, "Value -notmatch '", "'")?)?;
        has(
            between(script, "if ($hit) {", "Warn")?,
            &["$Device = 'Vulkan0'"],
        )?;
        let amd = "AMD Radeon(TM) Graphics (32143 MiB, 30536 MiB free)";
        let nvidia = "NVIDIA GeForce RTX 4090 (24138 MiB, 23370 MiB free)";
        for (devices, expected) in [
            (format!("Available devices:\n  Vulkan0: {amd}\n  Vulkan1: {nvidia}\n"), "Vulkan0"),
            (format!("  Vulkan0: {nvidia}\n  Vulkan1: {amd}"), "Vulkan1"),
            ("Vulkan0: NVIDIA RTX 4090\nVulkan1: Radeon RX 780M (Vulkan)\nVulkan2: Intel Graphics".into(), "Vulkan1"),
            (format!("  Vulkan0: NVIDIA GeForce RTX 4090 (with AMD profile)\n  Vulkan1: {amd}"), "Vulkan1"),
            ("  Vulkan0: NVIDIA RTX for AMD hosts\n".into(), ""),
            (format!("  Vulkan1: {nvidia}\n"), ""),
            ("  Vulkan0: Unknown Virtual Adapter (Virtual)\n".into(), ""),
        ] {
            let mut found = lines.captures_iter(&devices);
            let found = found.find(|m| wanted.is_match(&m[2]) && !refused.is_match(&m[2]));
            assert_eq!(found.map_or("", |m| m.get(1).unwrap().as_str()), expected, "{devices}");
        }
        Ok(())
    }),
    ("both its servers stay on the chosen low-power GPU", || {
        let script = text(IGPU_SCRIPT);
        has(
            script,
            &[
                r"\Software\Microsoft\DirectX\UserGpuPreferences",
                "-Value 'GpuPreference=1;'",
                "[ValidateSet('Server', 'Rpc')]",
            ],
        )?;
        for (name, program) in [("exe", "llama-server"), ("rpcExe", "rpc-server")] {
            let set = format!(r"\${name}\s*=\s*Join-Path \$binDir '{program}\.exe'");
            assert!(regex::Regex::new(&set)?.is_match(script), "{name}");
        }
        has(
            between(script, "\nEnsure-MiosGpuPreferences @(", "\n")?,
            &["$exe", "$rpcExe", "'ggml-rpc-server.exe'"],
        )?;
        let (_, started) = script
            .split_once("# ---- run server")
            .ok_or("no run section")?;
        let (rpc, server) = started.split_once("} else {").ok_or("no Rpc branch")?;
        // The matrix extension is off before the RPC server starts, or it would use the broken shaders.
        let (before, rpc) = rpc.split_once("& $rpcExe").ok_or("no RPC server")?;
        has(
            before,
            &[
                "if ($Mode -eq 'Rpc') {",
                "$env:GGML_VK_DISABLE_COOPMAT = '1'",
            ],
        )?;
        has(rpc, &["--device $Device "])?;
        // Without -fit off llama.cpp may move the model to the CPU unasked.
        let (_, server) = server.split_once("& $exe").ok_or("no server")?;
        has(server, &["--device $Device ", "-fit off "])
    }),
    ("the iGPU lane is a Quadlet inside the VM", || {
        assert_eq!(igpu_problems(settings()), [""; 0]);
        for key in [
            "model_file",
            "gpu_layers",
            "context",
            "threads",
            "device",
            "device_gid",
        ] {
            setting(&["llamacpp", "igpu", key]);
        }
        let faults: [Fault; 5] = [
            (
                |d| {
                    drop(
                        at(d, &["nodes", "local-igpu"])
                            .insert("host_served".into(), "x.cfg".into()),
                    )
                },
                "served from the Windows host",
            ),
            (
                |d| drop(at(d, &["containers"]).remove("mios-llm-igpu")),
                "no Quadlet",
            ),
            (
                |d| {
                    drop(
                        at(d, &["containers", "mios-llm-igpu", "Container"])
                            .insert("AddDevice".into(), "".into()),
                    )
                },
                "no render device",
            ),
            (
                |d| {
                    drop(
                        at(d, &["containers", "mios-llm-igpu", "Container"])
                            .insert("Exec".into(), "--port ${MIOS_PORTS_LLM_IGPU}".into()),
                    )
                },
                "Quadlet not on Vulkan",
            ),
            (
                |d| {
                    drop(
                        at(d, &["nodes", "local-igpu"])
                            .insert("endpoint".into(), "http://127.0.0.1/v1".into()),
                    )
                },
                "node not on the lane's port",
            ),
        ];
        for (plant, why) in faults {
            let mut data = settings().clone();
            plant(&mut data);
            assert_eq!(igpu_problems(&data), [why]);
        }
        Ok(())
    }),
    (
        "every RPC worker names a real node, port and backend",
        || {
            assert_eq!(rpc_problems(settings()), [""; 0]);
            for lane in ["igpu", "dgpu", "cpu", "phone", "cluster"] {
                setting(&["llamacpp", "distributed", "rpc_workers", lane]);
            }
            let igpu = setting(&["llamacpp", "distributed", "rpc_workers", "igpu"]);
            assert_eq!(igpu["port_key"].as_str(), Some("rpc_igpu"));
            setting(&["nodes", igpu["node"].as_str().unwrap()]);
            setting(&["nodes", "local-distributed"]);
            let faults: [Fault; 4] = [
                (
                    |d| drop(at(d, &["rpc_workers", "igpu"]).insert("node".into(), "nope".into())),
                    "igpu: unknown node",
                ),
                (
                    |d| drop(at(d, &["rpc_workers", "cpu"]).insert("backend".into(), "tpu".into())),
                    "cpu: backend",
                ),
                (
                    |d| {
                        drop(
                            at(d, &["vulkan"])
                                .insert("probe_extensions".into(), Value::Array(vec![])),
                        )
                    },
                    "probe_extensions",
                ),
                (|d| drop(d.remove("rpc_workers")), "no workers"),
            ];
            for (plant, why) in faults {
                let mut data = settings().clone();
                plant(at(&mut data, &["llamacpp", "distributed"]));
                assert_eq!(rpc_problems(&data), [why]);
            }
            Ok(())
        },
    ),
    (
        "no served model still goes through the retired RPC route",
        || {
            for map in ["llama-swap", "mios-llm-light-cpu"] {
                let map = text(&format!("usr/share/mios/llamacpp/{map}.yaml"));
                let code = map
                    .lines()
                    .filter(|line| !line.trim_start().starts_with('#'));
                let code = code.collect::<Vec<_>>().join("\n");
                has(&code, &["/app/llama-server"])?;
                lacks(
                    &code,
                    &["--rpc", "--tensor-split", "--split-mode", "federated"],
                )?;
            }
            let dropped = setting(&["llamacpp", "light_cpu_tier", "drop"]);
            assert!(!dropped
                .as_array()
                .unwrap()
                .contains(&"federated:32b".into()));
            Ok(())
        },
    ),
    ("every machine looks for the AI lanes of the others", || {
        let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
        assert!(preset
            .lines()
            .any(|line| line == "enable mios-mesh-lanes.timer"));
        let start = setting(&["units", "mios-mesh-lanes.service", "Service", "ExecStart"]);
        assert_eq!(start.as_str(), Some("/usr/libexec/mios/mios-mesh-lanes"));
        Ok(())
    }),
    (
        "the CPU node takes its model from the host's tier, last and before it starts",
        || {
            let unit = quadlet("mios-cpu-node.container", "")?;
            let set = |key: &str| setting(&["llamacpp", key]).as_str().unwrap();
            let exec = unit_values(&unit, "Container", "Exec");
            assert_eq!(exec.len(), 1);
            let exec: Vec<&str> = exec[0].split(' ').collect();
            let names = setting(&["generator", "placeholders"]).as_array().unwrap();
            for (flag, before, name) in [
                ("--model", "/models/", "MODEL_FILE"),
                ("--ctx-size", "", "CONTEXT"),
                ("--threads", "", "THREADS"),
                ("--threads-batch", "", "THREADS"),
                // One name for both, because K and V of different types run attention on the CPU.
                ("--cache-type-k", "", "CACHE_TYPE"),
                ("--cache-type-v", "", "CACHE_TYPE"),
            ] {
                let name = format!("MIOS_LLAMACPP_CPU_NODE_{name}");
                let value = exec
                    .iter()
                    .position(|word| *word == flag)
                    .map(|i| exec[i + 1]);
                assert_eq!(value, Some(&*format!("{before}${{{name}}}")), "{flag}");
                assert!(
                    names.contains(&name.clone().into()),
                    "{name} is filled in too early"
                );
            }
            let safe = setting(&["llamacpp", "tool_safe", "chat_kv"])
                .as_array()
                .unwrap();
            assert!(safe.contains(&set("cpu_node_cache_type").into()));
            let tiers = setting(&["llamacpp", "tiers", "cpu_node"])
                .as_array()
                .unwrap();
            assert!(
                tiers.iter().all(|tier| safe.contains(&tier["cache_type"])),
                "{tiers:?}"
            );
            let threads = tiers
                .iter()
                .map(|tier| tier["threads_fraction"].as_float().unwrap());
            let threads: Vec<f64> = threads.collect();
            assert!(
                threads.iter().all(|part| *part > 0.0 && *part <= 1.0) && threads.is_sorted(),
                "{threads:?}"
            );
            let ready = format!("{}/.ready", set("models_dir"));
            assert_eq!(unit_values(&unit, "Unit", "ConditionPathExists"), [&ready]);
            let tier = setting(&["llamacpp", "tier_policy", "env_dir"])
                .as_str()
                .unwrap();
            let tier = format!("-{tier}/cpu-node.env");
            assert_eq!(
                unit_values(&unit, "Service", "EnvironmentFile"),
                ["/etc/mios/install.env", &tier]
            );
            // The leading - lets the lane start on its fixed settings when no tier could be picked.
            let pick = "-/usr/bin/mios-gen model-tier --root / --lane cpu-node --apply";
            assert_eq!(unit_values(&unit, "Service", "ExecStartPre"), [pick]);

            for (unit_key, key) in [
                ("MemoryHigh", "cpu_node_memory_high"),
                ("MemoryMax", "cpu_node_memory_max"),
                ("MemorySwapMax", "cpu_node_memory_swap_max"),
            ] {
                assert_eq!(unit_values(&unit, "Service", unit_key), [set(key)]);
            }
            let percent = |key| set(key).strip_suffix('%').unwrap().parse::<f64>().unwrap();
            let (high, max) = (
                percent("cpu_node_memory_high"),
                percent("cpu_node_memory_max"),
            );
            // Measured on the 14 GB Blade: the 8B model with 32k context takes 62 % of its memory.
            assert!(62.0 < high && high < max && max <= 75.0, "{high} {max}");
            Ok(())
        },
    ),
    (
        "a GPU worker is armed with its own settings and a private cache",
        || {
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name);
            let read = |name: &str| fs::read_to_string(at(name)).unwrap_or_default();
            let first = "w1 nested/m.gguf 8601 all 32768 mios-heavy 2";
            has(&arm(dir.path(), &[], first).ok()?, &["Armed worker w1"])?;
            let settings = "WORKER_MODEL=nested/m.gguf\nWORKER_PORT=8601\nWORKER_NGL=all\nWORKER_CTX=32768\nWORKER_ALIAS=mios-heavy\n";
            assert_eq!(read("run/w1.env"), settings);
            assert_eq!(
                fs::metadata(at("slots/w1/cache"))?.permissions().mode() & 0o7777,
                0o700
            );
            assert_eq!(
                read("ready"),
                "8601 mios-heavy 2\n",
                "the served name is checked"
            );
            arm(dir.path(), &[], "w2 other.gguf 8602 12 4096 mios-second 2").ok()?;
            has(
                &read("run/w2.env"),
                &["WORKER_PORT=8602\nWORKER_NGL=12\nWORKER_CTX=4096\n"],
            )?;

            fs::create_dir(at("outside"))?;
            symlink(at("outside"), at("slots/link"))?;
            write(&at("notadir"), "");
            for (results, worker, why) in [
                (
                    ("START", "1"),
                    "stuck m.gguf 8603 all 8192 mios-failed 1",
                    "start failed",
                ),
                (
                    ("READY", "1"),
                    "other m.gguf 8604 all 8192 mios-wrong 1",
                    "model identity is not ready",
                ),
                (
                    ("ACTIVE", "0"),
                    "w1 changed.gguf 8601 all 8192 changed 1",
                    "active configuration differs",
                ),
                (
                    ("ACTIVE", "1"),
                    "link m.gguf 8605 all 8192 mios-slots 1",
                    "symlink refused",
                ),
                (
                    ("IN", "notadir"),
                    "slots m.gguf 8605 all 8192 mios-slots 1",
                    "cannot create private slot",
                ),
            ] {
                lacks(
                    &arm(dir.path(), &[results], worker).refused(why)?,
                    &["Armed worker"],
                )?;
            }
            assert_eq!(read("run/w1.env"), settings, "a running worker kept them");
            assert!(!at("outside/cache").exists());
            for name in ["link", "slots"] {
                assert!(!at(&format!("run/{name}.env")).exists(), "{name}");
                lacks(&read("systemctl"), &[&format!("mios-llm-worker@{name}")])?;
            }
            arm(dir.path(), &[("ACTIVE", "0")], first).ok()?;
            Ok(())
        },
    ),
    (
        "a worker is ready only when it serves the wanted model",
        || {
            let server = TcpListener::bind("127.0.0.1:0")?;
            let port = server.local_addr()?.port().to_string();
            std::thread::spawn(move || {
                for mut stream in server.incoming().flatten() {
                    let mut asked = [0; 4096];
                    let size = stream.read(&mut asked).unwrap_or(0);
                    if asked[..size].starts_with(b"GET /v1/models ") {
                        let _ = stream.write_all(
                            b"HTTP/1.0 200 OK\r\n\r\n{\"data\":[{\"id\":\"mios-heavy\"}]}",
                        );
                    }
                }
            });
            for (alias, code) in [("mios-heavy", 0), ("wrong-alias", 1)] {
                let ready = r#". "$1"; worker_ready "$2" "$3" "$4""#;
                let limit = if code == 0 { "20" } else { ".3" };
                let done = run("bash")
                    .args(["-c", ready, "ready", ARMER, &port, alias, limit])
                    .done()?;
                assert_eq!(done.code, code, "{alias}: {done:?}");
            }
            Ok(())
        },
    ),
    ("the worker plan follows the settings of the Blade", || {
        let dir = tempfile::tempdir()?;
        let slots = dir.path().join("slots");
        let port = setting(&["ports", "llm_heavy"]);
        let first = format!(
            "WORKER\tlocal-heavy\tnested/brain.gguf\t{port}\tall\t32768\tmios-heavy\t180\n"
        );
        let one = plan(&blade(dir.path())).ok()?;
        has(
            &one,
            &[
                "OK\t8320\t11000\t1\n",
                &first,
                &format!("\t{}\t", slots.display()),
            ],
        )?;
        let two = plan(&two_nodes(dir.path())).ok()?;
        has(
            &two,
            &[
                "OK\t10368\t11000\t2\n",
                &first,
                "WORKER\tsecond\tsecond.gguf\t8530\t12\t4096\tmios-second\t180\n",
            ],
        )
    }),
    (
        "a worker plan that is unsafe or too big is refused whole",
        || {
            let dir = tempfile::tempdir()?;
            let dir = dir.path();
            let good = blade(dir);
            write(&dir.join("outside.gguf"), "GGUFoutside");
            symlink(dir.join("outside.gguf"), dir.join("models/escape.gguf"))?;
            let (heavy, light) = (
                setting(&["ports", "llm_heavy"]),
                setting(&["ports", "llm_light"]),
            );
            let not_one_gpu = "gpu.cdi.nvidia.device must select one physical GPU UUID";
            let mut plans = Vec::new();
            for (change, why) in [
                ("gguf = '../escape.gguf'", "unsafe relative GGUF path"),
                (
                    &format!("gguf = '{}/models/second.gguf'", dir.display()),
                    "unsafe relative GGUF path",
                ),
                ("gguf = 'missing.gguf'", "[Errno 2] No such file"),
                (
                    "gguf = 'escape.gguf'",
                    "GGUF is missing or escapes model store",
                ),
                (
                    r#"model = "mios-heavy\nOTHER=bad""#,
                    "unresolved or unsafe nodes.local-heavy.model",
                ),
                (
                    "endpoint = 'http://remote.invalid:8520/v1'",
                    "worker endpoint must be a local",
                ),
                (
                    &format!("endpoint = 'http://localhost:{light}/v1'"),
                    "conflicting worker port",
                ),
                ("port = 8530", "conflicting worker port"),
                ("vram_mb = 0", "out of range nodes.local-heavy.vram_mb"),
                ("vram_mb = 11001", "oversubscribed aggregate worker VRAM"),
                ("lane = 'cpu'", "served worker must use dedicated gpu lane"),
                ("ngl = 0", "GPU worker ngl must be positive or all"),
                ("ctx = -1", "invalid integer nodes.local-heavy.ctx"),
            ] {
                let mut bad = good.clone();
                at(&mut bad, &["nodes", "local-heavy"]).extend(change.parse::<Table>()?);
                plans.push((bad, why));
            }
            for device in ["nvidia.com/gpu=all", "nvidia.com/gpu=0", ""] {
                let mut bad = good.clone();
                at(&mut bad, &["gpu", "cdi", "nvidia"]).insert("device".into(), device.into());
                plans.push((bad, not_one_gpu));
            }
            let mut bad = good.clone();
            let nodes = at(&mut bad, &["nodes"]);
            let node = nodes.remove("local-heavy").unwrap();
            nodes.insert("../../escape".into(), node);
            plans.push((bad, "unsafe worker node identifier"));
            let mut bad = two_nodes(dir);
            let taken = format!("http://localhost:{heavy}/v1");
            at(&mut bad, &["nodes", "second"]).insert("endpoint".into(), taken.into());
            plans.push((bad, "conflicting worker port"));

            let refused = |(bad, why): &(Table, &str)| -> Result<(), String> {
                let said = plan(bad).refused(&format!("REFUSE {why}"));
                let said = said.map_err(|e| format!("{why}: {e}"))?;
                lacks(&said, &["WORKER\t"]).map_err(|e| e.to_string())
            };
            std::thread::scope(|scope| {
                let checks = plans
                    .chunks(5)
                    .map(|some| scope.spawn(move || some.iter().try_for_each(refused)));
                let checks: Vec<_> = checks.collect();
                checks
                    .into_iter()
                    .try_for_each(|check| check.join().unwrap())
            })?;
            Ok(())
        },
    ),
    (
        "the worker's Quadlet waits for its settings file and passes them on",
        || {
            let dir = tempfile::tempdir()?;
            let host = blade(dir.path()).to_string();
            let unit = quadlet("mios-llm-worker@.container", &host)?;
            let env = "/run/mios/swarm/%i.env";
            for section in ["Container", "Service"] {
                assert_eq!(unit_values(&unit, section, "EnvironmentFile"), [env]);
            }
            let made = dir.path().display();
            assert_eq!(unit_values(&unit, "Container", "AddDevice"), [GPU]);
            has(
                &unit,
                &[
                    "--ctx-size ${WORKER_CTX}",
                    "--n-gpu-layers ${WORKER_NGL}",
                    "--alias ${WORKER_ALIAS}",
                    &format!("Volume={made}/models:/models:ro\n"),
                    &format!("ConditionPathExists={made}/models/.ready\n"),
                    &format!("{made}/slots/%i/cache\n"),
                ],
            )?;

            let quadlets = dir.path().join("quadlets");
            write(&quadlets.join("mios-llm-worker@.container"), &unit);
            write(
                &quadlets.join("mios-ai.pod"),
                &quadlet("mios-ai.pod", &host)?,
            );
            let podman = "/usr/libexec/podman/quadlet";
            if !Path::new(podman).exists() {
                return skip(format!("needs {podman}"));
            }
            let dry_run = || {
                let run = run(podman).args(["-dryrun"]);
                run.env("QUADLET_UNIT_DIRS", &quadlets).done()
            };
            let mut done = dry_run()?;
            // Podman before 5 does not know these two keys; everything checked below does without them.
            let mut known = unit.clone();
            for key in ["Entrypoint", "Pod"] {
                if done.err.contains(&format!("unsupported key '{key}'")) {
                    let lines = known.lines().filter(|l| !l.starts_with(&format!("{key}=")));
                    known = lines.collect::<Vec<_>>().join("\n");
                    write(&quadlets.join("mios-llm-worker@.container"), &known);
                    done = dry_run()?;
                }
            }
            let made = done.out + &done.err;
            assert_eq!(done.code, 0, "{made}");
            has(
                &made,
                &[
                    &format!("EnvironmentFile={env}"),
                    "--model /models/${WORKER_MODEL}",
                    "--alias ${WORKER_ALIAS}",
                    "--ctx-size ${WORKER_CTX}",
                ],
            )?;
            lacks(&made, &["/usr/share/containers/systemd/-/run/"])
        },
    ),
    (
        "the heavy lane starts only with enough free memory, three times in a row",
        || {
            guard_tools()?;
            let fine = guard(&HEALTHY)?.passed()?;
            assert_eq!(
                (fine.file("win.asked"), fine.file("sleeps")),
                ("x x x".into(), "2 2".into())
            );
            assert_eq!(fine.file("service"), "");
            for (win, asked, sleeps) in [
                (&["2048"][..], "x", ""),
                (&["3072"], "x", ""),
                (&["4095"], "x", ""),
                (&["4096", "4096", "4095"], "x x x", "2 2"),
            ] {
                let held = guard(&Guard { win, ..HEALTHY })?.held("start headroom")?;
                assert_eq!(
                    (held.file("win.asked"), held.file("sleeps")),
                    (asked.into(), sleeps.into()),
                    "{win:?}"
                );
            }
            guard(&Guard {
                wsl: "4607",
                ..HEALTHY
            })?
            .held("start headroom")?;
            guard(&Guard {
                vram: "6143",
                ..HEALTHY
            })?
            .held("start headroom")?;
            // Loading the model was seen to take 1229 MiB of the host.
            let mib = |key| setting(&GUARD_SECTION)[key].as_integer().unwrap();
            assert!(mib("windows_start_min_mib") - 1229 > mib("windows_run_min_mib"));

            let host = "[guard]\nwindows_start_min_mib = 5000\n";
            guard(&Guard {
                host,
                win: &["4999"],
                ..HEALTHY
            })?
            .held("start headroom")?;
            guard(&Guard {
                host,
                win: &["5000"],
                ..HEALTHY
            })?
            .passed()?;
            Ok(())
        },
    ),
    (
        "a running heavy lane is stopped after three low readings in a row",
        || {
            guard_tools()?;
            for (win, wsl, stops, sleeps) in [
                (&["3072", "2048", "2300"][..], "1536", 0, "10 10 10"),
                (
                    &["2047", "2047", "2048", "2047", "2047"],
                    "4608",
                    0,
                    "10 10 10 10 10",
                ),
                (&["2047"; 3], "4608", 1, "10 10"),
                (&["4096"; 3], "1535", 1, "10 10"),
                (&["FAIL"; 3], "4608", 1, "10 10"),
            ] {
                let ran = guard(&Guard {
                    mode: "watch",
                    win,
                    wsl,
                    ..HEALTHY
                })?
                .passed()?;
                assert_eq!(
                    (ran.stops(), ran.file("sleeps")),
                    (stops, sleeps.into()),
                    "{win:?} {wsl}"
                );
            }
            Ok(())
        },
    ),
    (
        "a reading the guard cannot trust holds the heavy lane back",
        || {
            guard_tools()?;
            for value in [
                "",
                "error 4096",
                "-1",
                "1.0",
                "0004096",
                "00010000",
                "2147483648",
            ] {
                let held = guard(&Guard {
                    win: &[value],
                    ..HEALTHY
                })?;
                held.held("a headroom probe returned invalid or missing data")?;
            }
            guard(&Guard {
                win: &["FAIL"],
                ..HEALTHY
            })?
            .held("a headroom probe failed")?;

            let probe = |vendor: &[(&str, &str)]| {
                guard(&Guard {
                    vendor,
                    probe: true,
                    ..HEALTHY
                })
            };
            let print = ("windows_probe_python", "'/bin/printf'");
            probe(&[])?.held("a headroom probe failed")?;
            for script in ["'error 4096'", r"'4096\n4096'"] {
                let held = probe(&[print, ("windows_probe_script", script)])?;
                held.held("a headroom probe returned invalid or missing data")?;
            }
            let fine = probe(&[print, ("windows_probe_script", "'4096'")])?.passed()?;
            assert_eq!(fine.file("sleeps"), "2 2");
            let slow = [
                ("windows_probe_python", "'/bin/sleep'"),
                ("windows_probe_script", "'30'"),
                ("probe_timeout_seconds", "1"),
            ];
            probe(&slow)?.held("a headroom probe failed")?;
            Ok(())
        },
    ),
    (
        "incomplete or wrong guard settings hold the heavy lane back before any probe",
        || {
            guard_tools()?;
            let invalid = |key: &str, value: &str| -> Check {
                let vendor = [(key, value)];
                let held = guard(&Guard {
                    vendor: &vendor,
                    ..HEALTHY
                })?;
                let held = held.held("invalid resource guard configuration")?;
                assert_eq!(held.file("win.asked"), "", "{key} = {value}");
                Ok(())
            };
            let shipped = setting(&GUARD_SECTION).as_table().unwrap();
            let numbers = shipped.iter().filter(|(_, value)| value.is_integer());
            let mut checked = 0;
            for (key, _) in numbers {
                for value in ["", "0", "-1", "true", "'3'", "1.5", "1.0", "2147483648"] {
                    invalid(key, value)?;
                }
                checked += 1;
            }
            assert_eq!(checked, 10);
            for (key, value) in [
                ("enabled", ""),
                ("enabled", "false"),
                ("enabled", "'true'"),
                ("windows_probe_python", ""),
                ("windows_probe_python", "''"),
                ("windows_probe_script", ""),
                ("windows_probe_script", "''"),
                ("windows_probe_script", r#""bad\npath""#),
                ("windows_start_min_mib", "2047"),
                ("wsl_start_min_mib", "1535"),
            ] {
                invalid(key, value)?;
            }
            let broken = guard(&Guard {
                broken: true,
                ..HEALTHY
            })?;
            let held = broken.held("invalid resource guard configuration")?;
            assert_eq!(held.file("win.asked"), "");
            Ok(())
        },
    ),
    (
        "mios-gpu-passthrough --heavy-guard is the guard's only entry",
        || {
            let entry = |args: &[&str]| {
                run("usr/libexec/mios/mios-gpu-passthrough")
                    .args(args)
                    .env("MIOS_GPU_PASSTHROUGH_CONF", "/nonexistent")
            };
            let start = entry(&["--heavy-guard", "start"]).done()?;
            assert_eq!(start.code, 2, "{start:?}");
            has(
                &start.err,
                &["usage: mios-gpu-passthrough --heavy-guard check|watch"],
            )?;
            let bogus = entry(&["--bogus"]).done()?;
            assert_eq!(bogus.code, 2, "{bogus:?}");
            has(&bogus.err, &["unknown option: --bogus"])?;
            let mode = fs::metadata(repo().join(GUARD))?.permissions().mode();
            assert_eq!(mode & 0o111, 0, "the guard is a library, not a program");
            lacks(text(GUARD), &["BASH_SOURCE[0]"])
        },
    ),
    ("the Settings page shows every setting of the guard", || {
        const SHOWN: &str = r##"
const at = process.argv[1], keys = process.argv.slice(2);
const { readFileSync } = await import("node:fs");
const toml = await import(at + "/usr/lib/mios/ts/portal/toml.ts");
const settings = await import(at + "/usr/lib/mios/ts/portal/settings.ts");
const shipped = readFileSync(at + "/usr/share/mios/mios.toml", "utf8");
const model = settings.makeModel(shipped, toml.parseToml(shipped), null);
for (const key of keys) {
  const path = settings.splitPath(key);
  // A small table is shown on the page of the table above it.
  const pages = [1, 2].map((up) => settings.settingsPage(model, "#", toml.pathId(path.slice(0, -up)), "", -1));
  if (pages.some((page) => page.includes('data-field="' + key + '"'))) console.log(key);
}"##;
        if !installed("node") {
            return skip("needs node");
        }
        let section = GUARD_SECTION.join(".");
        let shipped = setting(&GUARD_SECTION).as_table().unwrap();
        let keys: Vec<String> = shipped
            .keys()
            .map(|key| format!("{section}.{key}"))
            .collect();
        let shown = |keys: &[String]| {
            run("node")
                .args(["--no-warnings", "--input-type=module", "-e", SHOWN])
                .args([repo()])
                .args(keys)
                .ok()
        };
        assert_eq!(shown(&keys)?.lines().collect::<Vec<_>>(), keys);
        assert_eq!(shown(&[format!("{section}.no_such_key")])?, "");
        Ok(())
    }),
];
#[test]
fn ai_models_lanes() {
    table(CASES);
}
