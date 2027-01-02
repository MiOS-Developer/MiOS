// AI-hint: Native llama.cpp RPC discovery, resource admission and proof-gated OpenAI serving. RPC is an internal engine transport; public inference remains OpenAI compatible.
// AI-related: usr/share/mios/mios.toml [llamacpp.distributed], usr/share/mios/llamacpp/native/README.md
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MIB: u64 = 1024 * 1024;
const CONFIG: &str = "llamacpp.distributed";

#[path = "native_backends.rs"]
mod backends;
#[path = "native_sharing.rs"]
mod sharing;

#[derive(Subcommand, Debug)]
pub enum Action {
    /// Certify preserved real success/cancellation/peer-loss evidence for an exact artifact cohort.
    CertifyCohort {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        proof: PathBuf,
        #[arg(long)]
        apply: bool,
    },
    /// Verify a signed shared-pool lease against this host's protected pinned binding.
    VerifyShared {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        envelope: PathBuf,
    },
    /// Refresh protected worker facts before the one admitted coordinator starts.
    SharedPrepare {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
    },
    /// Refresh the root-signed shared-pool lease after process and real inference probes.
    SharedProof {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
    },
    /// Report this machine's actual native worker process identity over trusted SSH.
    WorkerSession {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Attest the actual running primary native process; --apply writes the short-lived root receipt.
    PrimaryProof {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
    },
    /// Refuse retired primary-engine profiles while preserving their configuration.
    PrimaryAdmission {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Evaluate the global llama.cpp-primary policy against explicit local backend probes.
    Capabilities {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        facts: Option<PathBuf>,
    },
    /// Discover online mesh peers and RPC devices. Unknown artifact provenance stays unverified.
    Discover {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Show validated producer inputs; does not build or install anything.
    BuildInputs {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Verify the installed exact-source engine manifest and every executable hash.
    VerifyArtifact {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Admit the CPU RPC worker; --exec replaces this process with the native worker.
    Worker {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        exec: bool,
    },
    /// Show which machines may reach this machine's worker; --apply opens its unit for exactly these.
    WorkerPeers {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long, default_value = "llama-rpc-server.service")]
        unit: String,
        #[arg(long)]
        apply: bool,
    },
    /// Verify cooperative-matrix support on the configured Vulkan RPC worker.
    CoopmatVerify {
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Plan one genuinely sharded model from fresh, provisioner-verified device facts.
    Plan {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        facts: PathBuf,
        #[arg(long)]
        sharing: bool,
    },
    /// Write a route only after checking a matching two-machine runtime proof.
    Apply {
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        facts: PathBuf,
        #[arg(long)]
        proof: PathBuf,
    },
    /// Admit and execute the proof-gated, loopback OpenAI llama-server.
    Serve {
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnginePolicy {
    primary: String,
    supplementary: String,
    supplementary_min_local_gpus: usize,
    primary_receipt_file: PathBuf,
    primary_receipt_max_age_s: u64,
    primary_probe_interval_s: u64,
}
/// What the engine's own log said about the GPU when it loaded the model. The log rotates, so the first
/// proof of a process keeps it; it counts for exactly that process.
#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct GpuLoad {
    process: sharing::Process,
    layers: u64,
    buffer_bytes: u64,
}
fn gpu_load(
    file: &Path,
    process: sharing::Process,
    device: &str,
    keep: bool,
    logs: impl FnOnce() -> Result<String, String>,
) -> Result<GpuLoad, String> {
    if let Ok(load) = load_json::<GpuLoad>(file) {
        if load.process == process {
            return Ok(load);
        }
    }
    let logs = logs()?;
    let largest = |pattern: &str| -> Result<f64, String> {
        let pattern = regex::Regex::new(pattern).map_err(|e| e.to_string())?;
        Ok(pattern
            .captures_iter(&logs)
            .filter_map(|v| v[1].parse::<f64>().ok())
            .fold(0.0, f64::max))
    };
    let layers = largest(r"offloaded ([0-9]+)/[0-9]+ layers to GPU")? as u64;
    if layers == 0 {
        return Err("native primary has no witnessed positive GPU layer offload".into());
    }
    // A processor also "offloads" layers; only a buffer on the GPU itself counts.
    let buffer = largest(&format!(
        r"{}.*model buffer size\s*=\s*([0-9.]+)\s*MiB",
        regex::escape(device)
    ))?;
    if buffer <= 0.0 {
        return Err("native primary has no witnessed positive native GPU model buffer".into());
    }
    let load = GpuLoad {
        process,
        layers,
        buffer_bytes: (buffer * MIB as f64) as u64,
    };
    if keep {
        write_json(
            file,
            &serde_json::to_value(&load).map_err(|e| e.to_string())?,
        )?;
    }
    Ok(load)
}
pub fn primary_engine(data: &toml::Value) -> Result<String, String> {
    if let Some(policy) = data.get("ai").and_then(|x| x.get("engine_policy")) {
        if policy.get("primary").and_then(toml::Value::as_str) != Some("llamacpp")
            || policy.get("supplementary").and_then(toml::Value::as_str) != Some("sglang")
            || policy
                .get("supplementary_min_local_gpus")
                .and_then(toml::Value::as_integer)
                .is_none_or(|n| n < 2)
        {
            return Err("engine policy must keep llama.cpp primary and restrict SGLang to a proven local multi-GPU supplement".into());
        }
    }
    let engine = data
        .get("ai")
        .and_then(|x| x.get("heavy_engine"))
        .and_then(toml::Value::as_str)
        .ok_or("missing ai.heavy_engine")?;
    if !["auto", "llamacpp", "llamacpp-vulkan"].contains(&engine) {
        return Err(format!("ai.heavy_engine={engine:?} is not an admitted primary llama.cpp profile; preserve legacy configuration and migrate the primary selector to auto, llamacpp or llamacpp-vulkan. SGLang is supplementary only after independent multi-GPU admission on one Blade; vLLM is not deployed."));
    }
    Ok(engine.into())
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComputeCapability {
    pub machine: String,
    pub physical_id: String,
    pub identity: String,
    pub kind: String,
    pub backend: String,
    pub native_probe: bool,
    pub sglang_probe: bool,
    pub compatibility_group: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityFacts {
    captured_unix_s: u64,
    machine: String,
    devices: Vec<ComputeCapability>,
}
fn engine_policy(policy: &EnginePolicy, facts: &CapabilityFacts) -> Result<Value, String> {
    if policy.primary != "llamacpp"
        || policy.supplementary != "sglang"
        || policy.supplementary_min_local_gpus < 2
        || !absolute(&policy.primary_receipt_file)
        || policy.primary_receipt_max_age_s == 0
        || policy.primary_receipt_max_age_s > 300
        || policy.primary_probe_interval_s == 0
        || policy.primary_probe_interval_s >= policy.primary_receipt_max_age_s
    {
        return Err("engine policy requires llama.cpp primary, bounded proof freshness and SGLang supplementary only for >=2 compatible local GPUs".into());
    }
    fresh(facts.captured_unix_s, 120)?;
    let supported = [
        "cpu", "cuda", "vulkan", "hip", "metal", "sycl", "cann", "hexagon", "openvino",
    ];
    let mut groups: std::collections::BTreeMap<(&str, &str), BTreeSet<&str>> =
        std::collections::BTreeMap::new();
    let devices:Vec<_>=facts.devices.iter().map(|d|{
        let kind_matches=match d.kind.as_str(){"cpu"=>d.backend=="cpu","gpu"=>["cuda","vulkan","hip","metal","sycl","openvino"].contains(&d.backend.as_str()),"npu"=>["cann","hexagon","openvino"].contains(&d.backend.as_str()),_=>false};
        let admitted=d.native_probe&&kind_matches&&supported.contains(&d.backend.as_str());
        if admitted&&d.kind=="gpu"&&d.machine==facts.machine&&d.sglang_probe&&["cuda","hip"].contains(&d.backend.as_str())&&!d.compatibility_group.is_empty()&&!d.physical_id.is_empty(){groups.entry((&d.backend,&d.compatibility_group)).or_default().insert(&d.physical_id);}
        json!({"device":d,"llamacpp_supported":admitted,"state":if admitted{"proven_native_backend"}else{"unsupported_unproven_backend"}})
    }).collect();
    let supplementary = groups
        .values()
        .any(|devices| devices.len() >= policy.supplementary_min_local_gpus);
    Ok(
        json!({"primary_engine":"llamacpp","supplementary_engine":if supplementary{Some("sglang")}else{None},"supplementary_reason":if supplementary{"compatible independently-probed GPUs on this one Blade"}else{"requires at least two locally compatible GPU devices and independent SGLang proof; mesh peers do not count"},"fallback_backend":"cpu","devices":devices,"unsupported_accelerators":"An NPU/TPU name alone proves no llama.cpp backend. Preserve identity and report unsupported until its actual backend/device probe succeeds."}),
    )
}

fn primary_proof(root: &Path, apply: bool) -> Result<Value, String> {
    if root != Path::new("/") {
        return Err("primary process proof requires the live root".into());
    }
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let ep: EnginePolicy = data
        .get("ai")
        .and_then(|x| x.get("engine_policy"))
        .ok_or("missing ai.engine_policy")?
        .clone()
        .try_into()
        .map_err(|e| format!("engine policy: {e}"))?;
    let result = (|| {
        primary_engine(&data)?;
        let (p, _, _, _) = Policy::load(root)?;
        let admitted = crate::gpu_topology::heavy_backend_plan(root, &data)?;
        let backend = admitted
            .get("backend")
            .and_then(Value::as_str)
            .filter(|v| ["cuda", "vulkan"].contains(v))
            .ok_or("no independently admitted native primary GPU backend")?;
        let device = admitted
            .get("device")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .ok_or("native GPU admission lacks an actual device")?;
        let inspect: Value = serde_json::from_str(&capture(
            Command::new("podman").args(["container", "inspect", "mios-llm-heavy"]),
            p.probe_timeout_s,
        )?)
        .map_err(|e| e.to_string())?;
        let item = inspect
            .as_array()
            .and_then(|v| v.first())
            .ok_or("primary container inspection is empty")?;
        let pid = item
            .pointer("/State/Pid")
            .and_then(Value::as_u64)
            .filter(|v| *v > 0)
            .ok_or("primary native container is not running")?;
        if item.pointer("/State/Running").and_then(Value::as_bool) != Some(true) {
            return Err("primary container is not running".into());
        }
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let process = sharing::process(pid as u32)?;
        let executable = process.executable_sha256.clone();
        if executable != hash_file(&proc.join("root/app/llama-server"))? {
            return Err(
                "running primary executable does not match the container's native llama-server"
                    .into(),
            );
        }
        let argv = fs::read(proc.join("cmdline")).map_err(|e| e.to_string())?;
        let argv: Vec<_> = argv
            .split(|v| *v == 0)
            .filter_map(|v| std::str::from_utf8(v).ok())
            .collect();
        let get = |key: &str| argv.windows(2).find_map(|v| (v[0] == key).then_some(v[1]));
        let model = data
            .get("nodes")
            .and_then(|v| v.get("local-heavy"))
            .and_then(|v| v.get("model"))
            .and_then(toml::Value::as_str)
            .ok_or("missing primary served model")?;
        let port = get("--port")
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or("native primary process lacks its concrete port")?;
        let configured = data
            .get("ports")
            .and_then(|v| v.get("llm_heavy"))
            .and_then(toml::Value::as_integer)
            .ok_or("missing primary port")?
            + data
                .get("ports")
                .and_then(|v| v.get("stack_id"))
                .and_then(toml::Value::as_integer)
                .unwrap_or(0)
                * 10000;
        if i64::from(port) != configured
            || get("--alias") != Some(model)
            || get("--device") != Some(device)
        {
            return Err(
                "native primary process port/model/device does not match admitted configuration"
                    .into(),
            );
        }
        let version = capture(
            Command::new("podman").args([
                "exec",
                "mios-llm-heavy",
                "/app/llama-server",
                "--version",
            ]),
            p.probe_timeout_s,
        )?;
        let image_id = item
            .get("Image")
            .and_then(Value::as_str)
            .ok_or("missing primary image identity")?;
        let image: Value = serde_json::from_str(&capture(
            Command::new("podman").args(["image", "inspect", image_id]),
            p.probe_timeout_s,
        )?)
        .map_err(|e| e.to_string())?;
        let labels = image
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|image| image.pointer("/Config/Labels"))
            .ok_or("primary image has no native source provenance")?;
        let source = native_source(&version, labels)?;
        let load = gpu_load(
            &ep.primary_receipt_file.with_file_name("primary-load.json"),
            process,
            device,
            apply,
            || {
                capture(
                    Command::new("podman").args(["logs", "--tail", "2000", "mios-llm-heavy"]),
                    p.probe_timeout_s,
                )
            },
        )?;
        let endpoint = format!("http://127.0.0.1:{port}/v1");
        capture(
            Command::new("curl").args([
                "--fail",
                "--silent",
                "--show-error",
                "--max-time",
                "5",
                &format!("http://127.0.0.1:{port}/health"),
            ]),
            p.probe_timeout_s,
        )?;
        let catalog: Value = serde_json::from_str(&capture(
            Command::new("curl").args([
                "--fail",
                "--silent",
                "--show-error",
                "--max-time",
                "5",
                &format!("{endpoint}/models"),
            ]),
            p.probe_timeout_s,
        )?)
        .map_err(|e| e.to_string())?;
        if !catalog
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.get("id").and_then(Value::as_str) == Some(model))
            })
        {
            return Err("native primary served model is not present on its bound endpoint".into());
        }
        if ep.primary_receipt_max_age_s == 0
            || ep.primary_receipt_max_age_s > 300
            || !absolute(&ep.primary_receipt_file)
        {
            return Err("invalid primary proof lifetime or destination".into());
        }
        let captured = now();
        Ok(
            json!({"schema":1,"engine":"llamacpp","backend":backend,"endpoint":endpoint,"endpoint_aliases":[format!("http://localhost:{port}/v1")],"model":model,"captured_unix_s":captured,"expires_unix_s":captured+ep.primary_receipt_max_age_s,"container_id":item.get("Id").and_then(Value::as_str).ok_or("missing container identity")?,"image_id":image_id,"process_id":pid,"executable_sha256":executable,"source_commit":source,"actual_native_device":device,"native_gpu_layers":load.layers,"native_gpu_buffer_bytes":load.buffer_bytes}),
        )
    })();
    finalize_primary_proof(root, &data, &ep, apply, result)
}

fn finalize_primary_proof(
    root: &Path,
    data: &toml::Value,
    ep: &EnginePolicy,
    apply: bool,
    result: Result<Value, String>,
) -> Result<Value, String> {
    if apply {
        // The heavy lane serves the signed copy to the other machines, and nothing else from this folder.
        let shared = data
            .get("llamacpp")
            .and_then(|v| v.get("heavy_proof_dir"))
            .and_then(toml::Value::as_str)
            .map(|folder| rooted(root, &Path::new(folder).join("primary.json")))
            .ok_or("missing llamacpp.heavy_proof_dir")?;
        let receipt = rooted(root, &ep.primary_receipt_file);
        match &result {
            Ok(value) => {
                sharing::publicly_readable_json(&receipt, value)?;
                if let Err(reason) = sharing::publish_primary(data, &shared, value) {
                    eprintln!("the other machines get no proof: {reason}");
                }
            }
            Err(_) => {
                for file in [&receipt, &shared] {
                    match fs::remove_file(file) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.to_string()),
                    }
                }
            }
        }
    }
    if apply {
        match result {
            Ok(value) => Ok(value),
            Err(reason) => {
                Ok(json!({"state":"unverified","reason":reason,"receipt_invalidated":true}))
            }
        }
    } else {
        result
    }
}

fn native_source(version: &str, labels: &Value) -> Result<String, String> {
    if labels
        .get("org.opencontainers.image.source")
        .and_then(Value::as_str)
        != Some("https://github.com/ggml-org/llama.cpp")
    {
        return Err("primary image does not declare the official native engine source".into());
    }
    let source = labels
        .get("org.opencontainers.image.revision")
        .and_then(Value::as_str)
        .filter(|s| {
            s.len() == 40
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .ok_or("primary image lacks an exact native source revision")?;
    let pattern = regex::Regex::new(r"commit ([0-9a-f]{7,40})").map_err(|e| e.to_string())?;
    let revision = pattern
        .captures(version)
        .and_then(|v| v.get(1))
        .map(|v| v.as_str())
        .ok_or("native primary version probe lacks source identity")?;
    if !source.starts_with(revision) {
        return Err(
            "actual native primary executable and its image source provenance disagree".into(),
        );
    }
    Ok(source.into())
}

fn capabilities(root: &Path, facts: Option<&Path>) -> Result<Value, String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let policy: EnginePolicy = data
        .get("ai")
        .and_then(|x| x.get("engine_policy"))
        .ok_or("missing [ai.engine_policy]")?
        .clone()
        .try_into()
        .map_err(|e| format!("engine policy: {e}"))?;
    let facts = match facts {
        Some(path) => load_json(path)?,
        None => {
            let machine = fs::read_to_string(rooted(root, Path::new("/etc/machine-id")))
                .unwrap_or_else(|_| "unknown-machine".into())
                .trim()
                .to_owned();
            let identity = fs::read_to_string(rooted(root, Path::new("/proc/cpuinfo")))
                .ok()
                .and_then(|text| {
                    text.lines().find_map(|l| {
                        l.strip_prefix("model name")
                            .and_then(|l| l.split_once(':'))
                            .map(|(_, s)| s.trim().to_owned())
                    })
                })
                .unwrap_or_else(|| "CPU (identity unavailable)".into());
            // The verified CPU producer establishes CPU capability only. It does not turn
            // unprobed NPU/TPU/PCI devices into working accelerators by naming them.
            let (native, _, _, _) = Policy::load(root)?;
            CapabilityFacts {
                captured_unix_s: now(),
                machine: machine.clone(),
                devices: vec![ComputeCapability {
                    machine,
                    physical_id: "cpu".into(),
                    identity,
                    kind: "cpu".into(),
                    backend: "cpu".into(),
                    native_probe: verify(root, &native).is_ok(),
                    sglang_probe: false,
                    compatibility_group: String::new(),
                }],
            }
        }
    };
    engine_policy(&policy, &facts)
}

/// Parsed `[llamacpp.distributed]` engine policy. Intentionally omits `deny_unknown_fields`:
/// `[llamacpp.distributed]` is a shared SSOT table that also carries sibling subtables owned
/// by other units (such as `rpc_workers` and `vulkan`); required fields remain mandatory and
/// validated by `Policy::validate`, while unknown sibling keys must not break proof units.
#[derive(Clone, Debug, Deserialize)]
pub struct Policy {
    pub engine: String,
    pub source_url: String,
    pub source_commit: String,
    pub build_base: String,
    pub image: String,
    pub build_jobs: u64,
    pub artifact_dir: PathBuf,
    pub facts_file: PathBuf,
    pub proof_file: PathBuf,
    pub route_file: PathBuf,
    pub model_name: String,
    pub worker_threads: u64,
    pub worker_memory_mib: u64,
    pub host_reserve_mib: u64,
    pub workspace_mib_per_device: u64,
    pub context: u64,
    pub parallel: u64,
    pub batch: u64,
    pub ubatch: u64,
    /// Regex of the tensors that stay on the machine that answers. Without it the whole
    /// vocabulary's scores cross the network for every word.
    pub host_tensors: String,
    /// llama.cpp's --spec-type; empty for none.
    pub speculative: String,
    /// Copies of a hybrid model's state that llama.cpp keeps for the next question. Each crosses the network.
    pub context_checkpoints: u64,
    pub max_fact_age_s: u64,
    pub max_proof_age_s: u64,
    pub probe_timeout_s: u64,
    pub min_machines: usize,
    /// Kinds of [nodes.*] lanes that leave their processors and memory to this engine while it serves. MiOS AI and the
    /// engine's units read it; here it is only part of the table, so that the table stays readable as a whole.
    #[serde(default)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub give_way_lanes: Vec<String>,
    /// [llamacpp.distributed.rpc_workers] and [llamacpp.distributed.vulkan]: the per-lane RPC workers and the Vulkan
    /// probe, read by the worker units. Part of the table so the table parses as a whole; the policy itself
    /// does not use them.
    #[serde(default)]
    #[allow(dead_code)]
    pub rpc_workers: Value,
    #[serde(default)]
    #[allow(dead_code)]
    pub vulkan: Value,
    #[serde(skip)]
    pub native_vram_reserve_mib: u64,
}

fn absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|v| matches!(v, Component::ParentDir))
}
fn rooted(root: &Path, path: &Path) -> PathBuf {
    root.join(path.strip_prefix("/").unwrap_or(path))
}
fn hash_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}
fn sha(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn fresh(when: u64, age: u64) -> Result<(), String> {
    if when > now().saturating_add(5) || now().saturating_sub(when) > age {
        Err("runtime evidence is stale or future-dated".into())
    } else {
        Ok(())
    }
}
fn load_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Result<T, String> {
    let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err("evidence must be a regular file no larger than 1 MiB".into());
    }
    serde_json::from_reader(File::open(path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("{}: {e}", path.display()))
}

impl Policy {
    fn load(root: &Path) -> Result<(Self, u16, u16, PathBuf), String> {
        let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
        let value = data
            .get("llamacpp")
            .and_then(|x| x.get("distributed"))
            .ok_or("missing [llamacpp.distributed]")?;
        let mut p: Self = value
            .clone()
            .try_into()
            .map_err(|e| format!("{CONFIG}: {e}"))?;
        p.native_vram_reserve_mib = data
            .get("llamacpp")
            .and_then(|v| v.get("heavy_fit_target_mib"))
            .and_then(toml::Value::as_integer)
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0 && *v <= 1_048_576)
            .ok_or("invalid SSOT native VRAM reserve")?;
        p.validate()?;
        let ports = data
            .get("ports")
            .ok_or("ports.stack_id must be a nonnegative integer")?;
        let stack = ports
            .get("stack_id")
            .and_then(toml::Value::as_integer)
            .filter(|x| *x >= 0)
            .ok_or("ports.stack_id must be a nonnegative integer")?;
        let offset = stack
            .checked_mul(10000)
            .ok_or("port stack offset overflow")?;
        let port = |key: &str, val: Option<&toml::Value>| {
            val.and_then(toml::Value::as_integer)
                .and_then(|x| x.checked_add(offset))
                .and_then(|x| u16::try_from(x).ok())
                .filter(|x| *x != 0)
                .ok_or_else(|| format!("effective ports.{key} must be a TCP port"))
        };
        let models = data
            .get("llamacpp")
            .and_then(|x| x.get("models_dir"))
            .and_then(toml::Value::as_str)
            .ok_or("missing llamacpp.models_dir")?;
        if !absolute(Path::new(models)) {
            return Err("llamacpp.models_dir must be absolute".into());
        }
        Ok((
            p,
            port("rpc_igpu", ports.get("rpc_igpu"))?,
            port("llm_distributed", ports.get("llm_distributed"))?,
            models.into(),
        ))
    }
    fn validate(&self) -> Result<(), String> {
        if self.engine != "llamacpp-rpc" {
            return Err(
                "unsupported native distributed engine; this producer serves llamacpp-rpc only"
                    .into(),
            );
        }
        if self.source_url != "https://github.com/ggml-org/llama.cpp.git"
            || self.source_commit.len() != 40
            || !self
                .source_commit
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err("native producer requires the official source and an exact lowercase 40-digit commit".into());
        }
        if !self.image.starts_with("localhost/")
            || self.image.chars().any(char::is_whitespace)
            || self.build_base.is_empty()
            || self.build_base.chars().any(char::is_whitespace)
        {
            return Err("invalid native producer image reference".into());
        }
        for path in [
            &self.artifact_dir,
            &self.facts_file,
            &self.proof_file,
            &self.route_file,
        ] {
            if !absolute(path) {
                return Err(
                    "native artifact/state paths must be absolute without parent traversal".into(),
                );
            }
        }
        if self.worker_threads == 0
            || self.worker_threads > 64
            || self.worker_memory_mib < 512
            || self.worker_memory_mib > 1_048_576
            || self.host_reserve_mib < 2048
            || self.host_reserve_mib > 1_048_576
            || self.workspace_mib_per_device < 256
            || self.workspace_mib_per_device > 1_048_576
            || self.context < 64
            || self.context > 131072
            || self.parallel == 0
            || self.parallel > 16
            || self.batch == 0
            || self.ubatch == 0
            || self.ubatch > self.batch
            || self.max_fact_age_s == 0
            || self.max_fact_age_s > 300
            || self.max_proof_age_s == 0
            || self.max_proof_age_s > 86400
            || self.probe_timeout_s == 0
            || self.probe_timeout_s > 30
            || self.min_machines < 2
            || self.min_machines > 16
            || self.build_jobs == 0
            || self.build_jobs > 8
            || self.context_checkpoints > 64
        {
            return Err(
                "native inference budgets or deadlines are outside the admitted bounds".into(),
            );
        }
        if self
            .host_tensors
            .chars()
            .any(|c| c.is_whitespace() || "=,".contains(c))
            || regex::Regex::new(&self.host_tensors).is_err()
            || !self
                .speculative
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-,".contains(&b))
        {
            return Err("invalid host_tensors pattern or speculative type".into());
        }
        if self.model_name.is_empty()
            || !self
                .model_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:./".contains(&b))
        {
            return Err("invalid distributed model name".into());
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u64,
    source_commit: String,
    backend: String,
    rpc: bool,
    target_arch: String,
    required_cpu_features: Vec<String>,
    files: std::collections::BTreeMap<String, String>,
}
fn verify(root: &Path, p: &Policy) -> Result<Value, String> {
    let dir = rooted(root, &p.artifact_dir);
    let manifest: Manifest = load_json(&dir.join("manifest.json"))?;
    if manifest.schema != 1
        || manifest.source_commit != p.source_commit
        || manifest.backend != "cpu"
        || !manifest.rpc
        || manifest.files.len() != 2
        || manifest.target_arch != std::env::consts::ARCH
    {
        return Err(
            "unsupported or incompatible native engine artifact manifest/architecture".into(),
        );
    }
    if !manifest.required_cpu_features.is_empty() {
        let cpuinfo = fs::read_to_string(rooted(root, Path::new("/proc/cpuinfo")))
            .map_err(|e| e.to_string())?;
        let flags = cpuinfo
            .lines()
            .find_map(|l| {
                l.strip_prefix("flags")
                    .and_then(|l| l.split_once(':'))
                    .map(|(_, v)| v.split_whitespace().collect::<BTreeSet<_>>())
            })
            .ok_or("cannot verify native artifact CPU instruction requirements")?;
        if manifest
            .required_cpu_features
            .iter()
            .any(|feature| !flags.contains(feature.as_str()))
        {
            return Err(
                "CPU does not support the native artifact's declared instruction requirements"
                    .into(),
            );
        }
    }
    for name in ["llama-server", "ggml-rpc-server"] {
        let expected = manifest
            .files
            .get(name)
            .filter(|h| sha(h))
            .ok_or("missing executable SHA-256 in native manifest")?;
        let path = dir.join(name);
        if fs::symlink_metadata(&path)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
            || hash_file(&path)? != *expected
        {
            return Err(format!("native artifact hash mismatch: {name}"));
        }
    }
    Ok(
        json!({"state":"supported", "engine":p.engine, "source_commit":manifest.source_commit, "backend":"cpu", "rpc":true}),
    )
}

/// Bounded native probes use files rather than pipes, so a verbose backend cannot deadlock on pipe capacity.
fn capture(cmd: &mut Command, timeout_s: u64) -> Result<String, String> {
    let out = tempfile::tempfile().map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut read = out.try_clone().map_err(|e| e.to_string())?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if start.elapsed() > Duration::from_secs(timeout_s) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "native probe exceeded {timeout_s}s and was terminated"
            ));
        }
        thread::sleep(Duration::from_millis(20));
    };
    read.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut text = String::new();
    read.take(1024 * 1024)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!(
            "native probe failed ({status}): {}",
            text.chars().take(2000).collect::<String>()
        ));
    }
    Ok(text)
}
fn tailnet(ip: Ipv4Addr) -> bool {
    let b = ip.octets();
    b[0] == 100 && (64..=127).contains(&b[1])
}
fn mesh(root: &Path, timeout: u64) -> Result<Value, String> {
    if root != Path::new("/") {
        return Err("network discovery runs only against the live root".into());
    }
    serde_json::from_str(&capture(
        Command::new("tailscale").args(["status", "--json"]),
        timeout,
    )?)
    .map_err(|e| e.to_string())
}
fn mesh_ips(data: &Value, own: bool) -> Vec<Ipv4Addr> {
    let mut out = BTreeSet::new();
    let mut add = |v: &Value| {
        if !v.get("Online").and_then(Value::as_bool).unwrap_or(false) {
            return;
        }
        if let Some(ips) = v.get("TailscaleIPs").and_then(Value::as_array) {
            for ip in ips {
                if let Some(ip) = ip
                    .as_str()
                    .and_then(|s| s.parse::<Ipv4Addr>().ok())
                    .filter(|ip| tailnet(*ip))
                {
                    out.insert(ip);
                }
            }
        }
    };
    if let Some(v) = data.get("Self") {
        add(v);
    }
    if !own {
        if let Some(peers) = data.get("Peer").and_then(Value::as_object) {
            for peer in peers.values() {
                add(peer);
            }
        }
    }
    out.into_iter().collect()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub machine: String,
    pub endpoint: SocketAddr,
    pub device: String,
    pub source_commit: String,
    pub available_bytes: u64,
    pub admitted_bytes: u64,
    pub backend: String,
    pub session_id: String,
    pub session_started_unix_s: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contract: Option<backends::Contract>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observation: Option<backends::Observation>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    pub captured_unix_s: u64,
    pub model: PathBuf,
    pub devices: Vec<Device>,
}

fn discover(root: &Path, p: &Policy, port: u16) -> Result<Value, String> {
    let artifact = verify(root, p);
    let inventory = mesh(root, p.probe_timeout_s)?;
    let candidates: Vec<_> = mesh_ips(&inventory, false)
        .into_iter()
        .take(64)
        .map(|ip| SocketAddr::new(IpAddr::V4(ip), port))
        .collect();
    let probes: Vec<_> = candidates
        .into_iter()
        .map(|addr| {
            thread::spawn(move || {
                (
                    addr,
                    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok(),
                )
            })
        })
        .collect();
    let reachable: Vec<_> = probes
        .into_iter()
        .filter_map(|p| p.join().ok())
        .filter_map(|(addr, ready)| ready.then_some(addr.to_string()))
        .collect();
    let devices = if artifact.is_ok() && !reachable.is_empty() {
        capture(
            Command::new(rooted(root, &p.artifact_dir).join("llama-server")).args([
                "--rpc",
                &reachable.join(","),
                "--list-devices",
            ]),
            p.probe_timeout_s,
        )
        .map(Value::String)
        .unwrap_or_else(|e| json!({"error":e}))
    } else {
        Value::Null
    };
    Ok(
        json!({"state":if artifact.is_ok(){"discovered_unverified"}else{"unsupported"}, "artifact":artifact.unwrap_or_else(|e|json!({"error":e})), "reachable_rpc_endpoints":reachable, "native_device_listing":devices, "reason":"Discovery does not attest remote artifact hashes or reserve their memory. A provisioner must supply fresh verified device facts before admission."}),
    )
}

/// What a worker may use: what the machine has free beyond its reserve, up to the limit.
fn worker_budget_mib(available: u64, p: &Policy) -> Result<u64, String> {
    let budget = available
        .saturating_sub(p.host_reserve_mib)
        .min(p.worker_memory_mib);
    if budget < p.workspace_mib_per_device.saturating_mul(2) {
        return Err(format!("RPC worker admission refused: {available} MiB available, needs {} MiB plus {} MiB host reserve", p.workspace_mib_per_device * 2, p.host_reserve_mib));
    }
    Ok(budget)
}

/// The addresses that may talk to this machine's worker, which has no sign-in of its own: the
/// other machines of the same Tailscale login that are MiOS nodes. Tagged devices, machines that
/// somebody shared and this machine's other devices are not among them.
fn worker_peers(inventory: &Value, data: &toml::Value) -> Vec<Ipv4Addr> {
    let hosts: BTreeSet<String> = data
        .get("nodes")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(_, node)| node.get("endpoint")?.as_str())
        .filter_map(|url| {
            let host = url.split("://").nth(1)?.split(['/', ':']).next()?;
            Some(host.trim_end_matches('.').to_ascii_lowercase())
        })
        .collect();
    let Some(owner) = inventory.pointer("/Self/UserID").and_then(Value::as_u64) else {
        return Vec::new();
    };
    let mut out = BTreeSet::new();
    for peer in inventory
        .get("Peer")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|peers| peers.values())
    {
        let tagged = peer
            .get("Tags")
            .and_then(Value::as_array)
            .is_some_and(|tags| !tags.is_empty());
        if tagged
            || peer.get("ShareeNode").and_then(Value::as_bool) == Some(true)
            || peer.get("UserID").and_then(Value::as_u64) != Some(owner)
        {
            continue;
        }
        let name = peer
            .get("DNSName")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let ips: Vec<Ipv4Addr> = peer
            .get("TailscaleIPs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|ip| ip.as_str()?.parse().ok())
            .filter(|ip| tailnet(*ip))
            .collect();
        if (!name.is_empty() && hosts.contains(&name))
            || ips.iter().any(|ip| hosts.contains(&ip.to_string()))
        {
            out.extend(ips);
        }
    }
    out.into_iter().collect()
}

/// Open the worker's socket filter (IPAddressDeny=any in its unit) for exactly these machines.
fn admit_peers(root: &Path, p: &Policy, unit: &str, apply: bool) -> Result<Value, String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let peers = worker_peers(&mesh(root, p.probe_timeout_s)?, &data);
    // set-property knows no names, unlike the unit file.
    let list = std::iter::once("127.0.0.0/8 ::1/128".to_string())
        .chain(peers.iter().map(ToString::to_string))
        .collect::<Vec<_>>()
        .join(" ");
    if apply {
        // An empty value first drops a machine that has left.
        capture(
            Command::new("systemctl").args([
                "set-property",
                "--runtime",
                unit,
                "IPAddressAllow=",
                &format!("IPAddressAllow={list}"),
            ]),
            p.probe_timeout_s,
        )?;
    }
    Ok(json!({"state":if apply {"applied"} else {"planned"}, "unit":unit, "allowed":list}))
}

fn worker(root: &Path, p: &Policy, port: u16, exec: bool) -> Result<Value, String> {
    verify(root, p)?;
    if let Some(device) = backends::local_device(root, p)? {
        if device.endpoint.port() != port {
            return Err("typed worker endpoint disagrees with SSOT RPC port".into());
        }
        return backends::worker(root, p, &device, exec);
    }
    let avail = crate::mem_admit::parse_available_mb(
        &fs::read_to_string(rooted(root, Path::new("/proc/meminfo"))).map_err(|e| e.to_string())?,
    )?;
    let budget = worker_budget_mib(avail, p)?;
    let bind = mesh(root, p.probe_timeout_s)
        .ok()
        .and_then(|v| mesh_ips(&v, true).first().copied())
        .unwrap_or(Ipv4Addr::LOCALHOST);
    let argv = vec![
        "--host".into(),
        bind.to_string(),
        "--port".into(),
        port.to_string(),
        "--device".into(),
        "CPU".into(),
        "--threads".into(),
        p.worker_threads.to_string(),
        "--cache".into(),
    ];
    if exec {
        if root != Path::new("/") {
            return Err("worker execution requires the live root".into());
        }
        let session = sharing::starting_session(&p.artifact_dir.join("ggml-rpc-server"))?;
        eprintln!(
            "MIOS_RPC_SESSION nonce={} source_commit={} endpoint={}:{} pid={} started_unix_s={}",
            session,
            p.source_commit,
            bind,
            port,
            std::process::id(),
            now()
        );
        let mut cmd = Command::new(p.artifact_dir.join("ggml-rpc-server"));
        cmd.args(&argv).env("GGML_RPC_NO_RDMA", "1");
        replace(cmd)?;
    }
    Ok(
        json!({"state":"admitted", "bind":bind, "backend":"cpu", "memory_budget_bytes":budget*MIB, "argv":argv}),
    )
}

// Parse metadata only: no tensor bytes or executable model templates are evaluated.
fn num<R: Read>(r: &mut R, n: usize) -> Result<u64, String> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b[..n]).map_err(|e| e.to_string())?;
    Ok(u64::from_le_bytes(b))
}
fn string<R: Read + Seek>(r: &mut R, retain: bool) -> Result<String, String> {
    let n = num(r, 8)?;
    if n > 64 * 1024 * 1024 {
        return Err("GGUF string exceeds metadata bound".into());
    }
    if !retain {
        r.seek(SeekFrom::Current(
            i64::try_from(n).map_err(|e| e.to_string())?,
        ))
        .map_err(|e| e.to_string())?;
        return Ok(String::new());
    }
    if n > 4096 {
        return Err("GGUF key exceeds bound".into());
    }
    let mut b = vec![0; n as usize];
    r.read_exact(&mut b).map_err(|e| e.to_string())?;
    String::from_utf8(b).map_err(|e| e.to_string())
}
fn skip<R: Read + Seek>(r: &mut R, typ: u64) -> Result<Option<u64>, String> {
    match typ {
        0 | 1 | 7 => num(r, 1).map(Some),
        2 | 3 => num(r, 2).map(Some),
        4..=6 => num(r, 4).map(Some),
        10..=12 => num(r, 8).map(Some),
        8 => {
            string(r, false)?;
            Ok(None)
        }
        9 => {
            let t = num(r, 4)?;
            let n = num(r, 8)?;
            if n > 10_000_000 || t == 9 {
                return Err("unsupported GGUF metadata array".into());
            }
            for _ in 0..n {
                skip(r, t)?;
            }
            Ok(None)
        }
        _ => Err("unknown GGUF metadata type".into()),
    }
}
#[derive(Debug)]
struct Geometry {
    context: u64,
    file_type: u64,
    layer_weights: Vec<u64>,
    kv_widths: Vec<u64>,
    kv_key_widths: Vec<u64>,
    kv_value_widths: Vec<u64>,
    shared_weights: u64,
    architecture: String,
    input_weights: u64,
    output_weights: u64,
    unplaced_weights: u64,
    layer_largest_tensor: Vec<u64>,
    output_largest_tensor: u64,
}
fn geometry(path: &Path) -> Result<Geometry, String> {
    let mut r = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    if num(&mut r, 4)? != 0x46554747 || !matches!(num(&mut r, 4)?, 2 | 3) {
        return Err("model must be GGUF v2/v3".into());
    }
    let tensors = num(&mut r, 8)?;
    let count = num(&mut r, 8)?;
    if count > 100_000 || tensors == 0 || tensors > 1_000_000 {
        return Err("GGUF metadata/tensor count exceeds bound or has no tensors".into());
    }
    let mut vals = std::collections::BTreeMap::new();
    let mut arrays = std::collections::BTreeMap::new();
    let mut arch = String::new();
    for _ in 0..count {
        let key = string(&mut r, true)?;
        let typ = num(&mut r, 4)?;
        if key == "general.architecture" && typ == 8 {
            arch = string(&mut r, true)?;
        } else if typ == 9
            && (key.ends_with(".attention.head_count") || key.ends_with(".attention.head_count_kv"))
        {
            let typ = num(&mut r, 4)?;
            let len = num(&mut r, 8)?;
            if len == 0 || len > 256 || !matches!(typ, 0 | 2 | 4 | 10) {
                return Err("unsupported per-layer GGUF attention geometry".into());
            }
            let mut values = Vec::new();
            for _ in 0..len {
                values.push(skip(&mut r, typ)?.ok_or("invalid attention geometry")?);
            }
            arrays.insert(key, values);
        } else if let Some(value) = skip(&mut r, typ)? {
            vals.insert(key, value);
        }
    }
    if ![
        "llama",
        "qwen2",
        "qwen3",
        "gemma",
        "gemma2",
        "gemma3",
        "granite",
        "lfm2",
        // Mixture-of-experts and hybrid families: same KV keys. A hybrid's recurrent layers count as
        // attention, which is more than they need.
        "qwen2moe",
        "qwen3moe",
        "granitemoe",
        "granitehybrid",
        "gpt-oss",
        "lfm2moe",
        "olmoe",
        "qwen35",
        "qwen35moe",
    ]
    .contains(&arch.as_str())
    {
        return Err(format!("unsupported GGUF KV geometry: {arch}"));
    }
    let get = |k: &str| {
        vals.get(&format!("{arch}.{k}"))
            .copied()
            .filter(|x| *x > 0)
            .ok_or_else(|| format!("missing GGUF {arch}.{k}"))
    };
    let layers = get("block_count")?;
    let hidden = get("embedding_length")?;
    let context = get("context_length")?;
    if layers > 256 || hidden > 32768 || context > 16_777_216 {
        return Err("GGUF geometry exceeds admitted bounds".into());
    }
    let file_type = vals
        .get("general.file_type")
        .copied()
        .ok_or("GGUF has no actual file_type quantization metadata")?;
    let layer_values = |key: &str, default: u64| -> Result<Vec<u64>, String> {
        let key = format!("{arch}.attention.{key}");
        if let Some(values) = arrays.get(&key) {
            if values.len() != layers as usize {
                return Err("attention geometry does not match block_count".into());
            }
            Ok(values.clone())
        } else {
            Ok(vec![
                vals.get(&key).copied().unwrap_or(default);
                layers as usize
            ])
        }
    };
    let heads = layer_values("head_count", 1)?;
    let kv_heads = layer_values("head_count_kv", heads[0])?;
    let mut kv_widths = Vec::new();
    let mut kv_key_widths = Vec::new();
    let mut kv_value_widths = Vec::new();
    for (n_head, n_kv) in heads.into_iter().zip(kv_heads) {
        if n_head == 0 || n_head > 1024 || n_kv > n_head {
            return Err("unsupported attention head geometry".into());
        }
        if n_kv == 0 && !(arch.starts_with("lfm2") || arch == "granitehybrid") {
            return Err("zero KV heads require a supported hybrid geometry".into());
        }
        let head_dim = hidden.div_ceil(n_head);
        let key_dim = vals
            .get(&format!("{arch}.attention.key_length"))
            .copied()
            .unwrap_or(head_dim);
        let value_dim = vals
            .get(&format!("{arch}.attention.value_length"))
            .copied()
            .unwrap_or(head_dim);
        if key_dim == 0 || value_dim == 0 || key_dim > 32768 || value_dim > 32768 {
            return Err("unsupported KV head dimensions".into());
        }
        kv_key_widths.push(n_kv.checked_mul(key_dim).ok_or("KV key width overflow")?);
        kv_value_widths.push(
            n_kv.checked_mul(value_dim)
                .ok_or("KV value width overflow")?,
        );
        kv_widths.push(
            n_kv.checked_mul(
                key_dim
                    .checked_add(value_dim)
                    .ok_or("KV dimension overflow")?,
            )
            .ok_or("KV dimension overflow")?,
        );
    }
    // Tensor offsets include alignment padding, giving a safe per-layer weight bound
    // without relying on average layer size (hybrid/MoE blocks need not be uniform).
    let mut offsets = Vec::new();
    for _ in 0..tensors {
        let name = string(&mut r, true)?;
        let dimensions = num(&mut r, 4)?;
        if dimensions == 0 || dimensions > 4 {
            return Err("invalid tensor dimensions".into());
        }
        for _ in 0..dimensions {
            if num(&mut r, 8)? == 0 {
                return Err("zero tensor dimension".into());
            }
        }
        let _kind = num(&mut r, 4)?;
        let offset = num(&mut r, 8)?;
        offsets.push((offset, name));
    }
    let alignment = vals.get("general.alignment").copied().unwrap_or(32);
    if alignment == 0 || alignment > 65536 || !alignment.is_power_of_two() {
        return Err("invalid GGUF alignment".into());
    }
    let start = r
        .stream_position()
        .map_err(|e| e.to_string())?
        .div_ceil(alignment)
        .checked_mul(alignment)
        .ok_or("tensor offset overflow")?;
    let end = fs::metadata(path)
        .map_err(|e| e.to_string())?
        .len()
        .checked_sub(start)
        .ok_or("GGUF tensor data is truncated")?;
    offsets.sort_by_key(|(offset, _)| *offset);
    let mut layer_weights = vec![0u64; layers as usize];
    let mut shared_weights = 0u64;
    let mut input_weights = 0u64;
    let mut output_weights = 0u64;
    let mut unplaced_weights = 0u64;
    let mut layer_largest_tensor = vec![0u64; layers as usize];
    let mut output_largest_tensor = 0u64;
    for (i, (offset, name)) in offsets.iter().enumerate() {
        // GGUF tensor payloads must not alias. Adjacent offsets make this scan
        // linear after sorting, even for large (bounded) tensor catalogs.
        let next = offsets.get(i + 1).map(|(next, _)| *next).unwrap_or(end);
        let bytes = next
            .checked_sub(*offset)
            .filter(|size| *size > 0 && next <= end)
            .ok_or("invalid/truncated tensor offset")?;
        if let Some(block) = name
            .strip_prefix("blk.")
            .and_then(|name| name.split('.').next())
            .and_then(|name| name.parse::<usize>().ok())
        {
            let slot = layer_weights
                .get_mut(block)
                .ok_or("tensor block exceeds GGUF block_count")?;
            *slot = slot.checked_add(bytes).ok_or("layer weight overflow")?;
            layer_largest_tensor[block] = layer_largest_tensor[block].max(bytes);
        } else {
            match name.as_str() {
                "token_embd.weight" => {
                    input_weights = input_weights
                        .checked_add(bytes)
                        .ok_or("input weight overflow")?
                }
                "output.weight" | "output_norm.weight" => {
                    output_weights = output_weights
                        .checked_add(bytes)
                        .ok_or("output weight overflow")?;
                    output_largest_tensor = output_largest_tensor.max(bytes);
                }
                _ => {
                    unplaced_weights = unplaced_weights
                        .checked_add(bytes)
                        .ok_or("unplaced weight overflow")?
                }
            }
            shared_weights = shared_weights
                .checked_add(bytes)
                .ok_or("shared weight overflow")?;
        }
    }
    if layer_weights.contains(&0) {
        return Err("GGUF layer weight placement is unsupported or incomplete".into());
    }
    Ok(Geometry {
        context,
        file_type,
        layer_weights,
        kv_widths,
        kv_key_widths,
        kv_value_widths,
        shared_weights,
        architecture: arch,
        input_weights,
        output_weights,
        unplaced_weights,
        layer_largest_tensor,
        output_largest_tensor,
    })
}

fn actual_quant_floor(data: &toml::Value, name: &str, file_type: u64) -> Result<(), String> {
    let floor = crate::light_tiers::Floor::from_ssot(data)?;
    if !floor.chat_kv.iter().any(|kind| kind == "q8_0") {
        return Err("q8_0 native cache is excluded by the configured tool-safe floor".into());
    }
    let mut facts = crate::light_tiers::gguf_facts(data)?
        .get(name)
        .cloned()
        .ok_or("distributed model lacks a registered tool-safe model identity")?;
    if facts.kind != "chat" {
        return Err("native distributed chat route requires a registered chat model".into());
    }
    facts.quant = match file_type {
        0 => "F32",
        1 => "F16",
        7 => "Q8_0",
        14 => "Q4_K_S",
        15 => "Q4_K_M",
        16 => "Q5_K_S",
        17 => "Q5_K_M",
        18 => "Q6_K",
        32 => "BF16",
        38 => "MXFP4",
        _ => {
            return Err(
                "actual GGUF quantization is unsupported by native tool-safe admission".into(),
            )
        }
    }
    .into();
    match floor.quant_violation(name, &facts) {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    source_commit: String,
    model_sha256: String,
    model: String,
    model_name: String,
    context: u64,
    parallel: u64,
    devices: Vec<Device>,
    split: Vec<u64>,
    required_bytes: u64,
    per_device_required_bytes: Vec<u64>,
    argv: Vec<String>,
    plan_sha256: String,
}
fn checked_plan(
    root: &Path,
    p: &Policy,
    rpc_port: u16,
    http_port: u16,
    models: &Path,
    facts: &Facts,
) -> Result<Plan, String> {
    let result = plan(root, p, rpc_port, http_port, models, facts)?;
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let name = facts
        .model
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("model has no UTF-8 catalog name")?;
    actual_quant_floor(
        &data,
        name,
        geometry(&rooted(root, &facts.model))?.file_type,
    )?;
    let help = capture(
        Command::new(rooted(root, &p.artifact_dir).join("llama-server")).arg("--help"),
        p.probe_timeout_s,
    )?;
    let supported: BTreeSet<_> = help
        .split_whitespace()
        .map(|v| v.trim_end_matches(','))
        .collect();
    for arg in result.argv.iter().filter(|arg| arg.starts_with("--")) {
        if !supported.contains(arg.as_str()) {
            return Err(format!(
                "the actual native engine does not advertise required option {arg}"
            ));
        }
    }
    Ok(result)
}
fn plan(
    root: &Path,
    p: &Policy,
    rpc_port: u16,
    http_port: u16,
    models: &Path,
    facts: &Facts,
) -> Result<Plan, String> {
    verify(root, p)?;
    fresh(facts.captured_unix_s, p.max_fact_age_s)?;
    if !absolute(&facts.model) || !facts.model.starts_with(models) {
        return Err("model must be under the SSOT models directory".into());
    }
    let model = rooted(root, &facts.model);
    let real = fs::canonicalize(&model).map_err(|e| e.to_string())?;
    let real_models = fs::canonicalize(rooted(root, models)).map_err(|e| e.to_string())?;
    if !real.starts_with(&real_models) {
        return Err("model symlink escapes the SSOT models directory".into());
    }
    let size = fs::metadata(&real).map_err(|e| e.to_string())?.len();
    let geometry = geometry(&real)?;
    if p.context > geometry.context {
        return Err("requested context exceeds GGUF context_length".into());
    }
    // The server asks for a q8_0 K/V cache: 34 bytes for 32 values. Rows that do not fill whole
    // blocks fall back to f16. Non-attention state is covered by the workspace reserve.
    let kv_layers = (0..geometry.kv_widths.len())
        .map(|layer| {
            let whole = geometry.kv_key_widths[layer] % 32 == 0
                && geometry.kv_value_widths[layer] % 32 == 0;
            let elements = geometry.kv_widths[layer]
                .checked_mul(p.context)
                .and_then(|x| x.checked_mul(p.parallel))
                .ok_or("KV budget overflow")?;
            if whole {
                (elements / 32).checked_mul(34)
            } else {
                elements.checked_mul(2)
            }
            .ok_or("KV budget overflow")
        })
        .collect::<Result<Vec<_>, _>>()?;
    // What every worker may hold besides its layers: nothing that stays on the host.
    let shared = if p.host_tensors.is_empty() {
        geometry.shared_weights
    } else {
        geometry.unplaced_weights
    };
    let kv = kv_layers
        .iter()
        .try_fold(0u64, |sum, n| sum.checked_add(*n))
        .ok_or("KV total overflow")?;
    if facts.devices.len() < p.min_machines || facts.devices.len() > 16 {
        return Err("native distribution requires 2..16 admitted devices".into());
    }
    let typed = facts.devices.iter().any(|d| d.contract.is_some());
    if typed && facts.devices.iter().any(|d| d.contract.is_none()) {
        return Err("schema2 native cohorts require a typed contract on every worker".into());
    }
    let local_machine = if typed {
        Some(
            fs::read_to_string(rooted(root, Path::new("/etc/machine-id")))
                .map_err(|e| e.to_string())?
                .trim()
                .to_string(),
        )
    } else {
        None
    };
    let mut machines = BTreeSet::new();
    let mut endpoints = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut split = Vec::new();
    for (index, d) in facts.devices.iter().enumerate() {
        let mesh_addr = matches!(d.endpoint.ip(),IpAddr::V4(ip) if tailnet(ip));
        let transport_ok = if let Some(c) = &d.contract {
            if c.local_rpc {
                d.endpoint.ip().is_loopback()
                    && local_machine.as_deref() == Some(d.machine.as_str())
            } else {
                mesh_addr
            }
        } else {
            mesh_addr
        };
        if !transport_ok
            || d.endpoint.port() != rpc_port
            || d.source_commit != p.source_commit
            || (!typed && d.backend != "cpu")
            || d.machine.is_empty()
            || !sha(&d.session_id)
            || !names.insert(d.device.clone())
            || !endpoints.insert(d.endpoint)
            || d.device != format!("RPC{index}")
        {
            return Err("device facts must bind ordered RPC devices, current sessions, exact source and trusted physical mesh/local transport".into());
        }
        if d.session_started_unix_s == 0 || d.session_started_unix_s > now().saturating_add(5) {
            return Err("worker session has no valid kernel process start observation".into());
        }
        machines.insert(d.machine.clone());
        if let Some(c) = &d.contract {
            c.admit(d, p)?;
            split.push(c.split_weight);
        } else {
            if d.admitted_bytes > p.worker_memory_mib * MIB
                || d.admitted_bytes
                    .checked_add(p.host_reserve_mib * MIB)
                    .is_none_or(|reserved| reserved > d.available_bytes)
            {
                return Err("device reservation plus host reserve exceeds admitted worker or currently available memory".into());
            }
            let available = d
                .admitted_bytes
                .checked_sub(p.workspace_mib_per_device * MIB)
                .and_then(|n| n.checked_sub(shared))
                .filter(|x| *x >= MIB)
                .ok_or(
                    "device has no capacity after shared tensor/cache and workspace reservations",
                )?;
            split.push(available / MIB);
        }
    }
    if machines.len() < p.min_machines {
        return Err("a distributed route requires distinct physical machine identities".into());
    }
    let (required, usage) = if typed {
        let usage = backends::reservations(&geometry, &facts.devices, p)?;
        let required = usage
            .iter()
            .try_fold(0u64, |sum, n| sum.checked_add(*n))
            .ok_or("backend reservation overflow")?;
        (required, usage)
    } else {
        // The weights count once: what --cache keeps on the worker's disk is page cache, which the
        // kernel takes back. The incoming tensor and the compute buffers use the workspace reserve.
        let required = size.checked_add(kv).ok_or("model memory budget overflow")?;
        let capacity = split
            .iter()
            .try_fold(0u64, |s, x| s.checked_add(*x * MIB))
            .ok_or("capacity overflow")?;
        if required > capacity {
            return Err(format!("native inference admission refused: weights+KV need {required} bytes, devices provide {capacity} after workspace reserves"));
        }
        // Reproduce source713 llama-model.cpp's f32 cumulative split and upper_bound
        // placement for --n-gpu-layers all, including the output layer. Shared tensors
        // are conservatively reserved on EVERY worker, including tied output copies.
        let total: f32 = split.iter().map(|v| *v as f32).sum();
        let mut accumulated = 0f32;
        let cumulative: Vec<f32> = split
            .iter()
            .map(|v| {
                accumulated += *v as f32;
                accumulated / total
            })
            .collect();
        let mut usage = vec![
            shared
                .checked_add(p.workspace_mib_per_device * MIB)
                .ok_or("workspace overflow")?;
            facts.devices.len()
        ];
        let layers = geometry.layer_weights.len();
        for (index, (weights, kv)) in geometry.layer_weights.iter().zip(kv_layers).enumerate() {
            let fraction = index as f32 / (layers + 1) as f32;
            let device = cumulative
                .iter()
                .position(|v| *v > fraction)
                .ok_or("invalid native layer split")?;
            usage[device] = usage[device]
                .checked_add(*weights)
                .and_then(|n| n.checked_add(kv))
                .ok_or("device allocation overflow")?;
        }
        for (d, bytes) in facts.devices.iter().zip(&usage) {
            if *bytes > d.admitted_bytes {
                return Err(format!("native whole-layer weights+KV+shared tensors+workspace need {bytes} bytes on {}, beyond its {} byte reservation",d.device,d.admitted_bytes));
            }
        }
        (required, usage)
    };
    let endpoints = facts
        .devices
        .iter()
        .map(|d| d.endpoint.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let devices = facts
        .devices
        .iter()
        .map(|d| d.device.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let proportions = split
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut argv = vec![
        "--model".into(),
        facts.model.display().to_string(),
        "--alias".into(),
        p.model_name.clone(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        http_port.to_string(),
        "--rpc".into(),
        endpoints,
        "--device".into(),
        devices,
        "--split-mode".into(),
        "layer".into(),
        "--tensor-split".into(),
        proportions,
        "--n-gpu-layers".into(),
        "all".into(),
        "--ctx-size".into(),
        (p.context * p.parallel).to_string(),
        "--parallel".into(),
        p.parallel.to_string(),
        "--threads".into(),
        p.worker_threads.to_string(),
        "--batch-size".into(),
        p.batch.to_string(),
        "--ubatch-size".into(),
        p.ubatch.to_string(),
        "--cache-type-k".into(),
        "q8_0".into(),
        "--cache-type-v".into(),
        "q8_0".into(),
        "--flash-attn".into(),
        "on".into(),
        "--cache-ram".into(),
        "0".into(),
        "--fit".into(),
        "off".into(),
        // Waiting for another machine is not work: no busy loop on the person's processor.
        "--poll".into(),
        "0".into(),
    ];
    argv.extend([
        "--ctx-checkpoints".into(),
        p.context_checkpoints.to_string(),
    ]);
    if !p.host_tensors.is_empty() {
        argv.extend([
            "--override-tensor".into(),
            format!("{}=CPU", p.host_tensors),
        ]);
    }
    if !p.speculative.is_empty() {
        argv.extend(["--spec-type".into(), p.speculative.clone()]);
    }
    if typed {
        argv.extend(["--jinja".into(), "--slots".into()]);
    }
    let mut out = Plan {
        source_commit: p.source_commit.clone(),
        model_sha256: hash_file(&real)?,
        model: facts.model.display().to_string(),
        model_name: p.model_name.clone(),
        context: p.context,
        parallel: p.parallel,
        devices: facts.devices.clone(),
        split,
        required_bytes: required,
        per_device_required_bytes: usage,
        argv,
        plan_sha256: String::new(),
    };
    // Observed availability is re-admitted on every plan, but ordinary host
    // telemetry changes must not invalidate an otherwise identical reservation.
    let mut identity = serde_json::to_value(&out).map_err(|e| e.to_string())?;
    for device in identity["devices"]
        .as_array_mut()
        .ok_or("missing plan devices")?
    {
        let object = device.as_object_mut().ok_or("invalid plan device")?;
        object.remove("available_bytes");
        object.remove("observation");
    }
    out.plan_sha256 = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&identity).map_err(|e| e.to_string())?)
    );
    Ok(out)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    captured_unix_s: u64,
    plan_sha256: String,
    source_commit: String,
    completion: LogRef,
    cancel_before: LogRef,
    cancel_after: LogRef,
    cancel_transport: LogRef,
    missing_peer: LogRef,
    peers: Vec<PeerProof>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerProof {
    endpoint: SocketAddr,
    log: PathBuf,
    log_sha256: String,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogRef {
    path: PathBuf,
    sha256: String,
}
fn witness(root: &Path, reference: &LogRef) -> Result<String, String> {
    if !absolute(&reference.path) || !sha(&reference.sha256) {
        return Err("invalid proof witness path/hash".into());
    }
    let path = rooted(root, &reference.path);
    String::from_utf8(evidence(&path, Some(&reference.sha256))?).map_err(|e| e.to_string())
}
// Only a privileged provisioner may collect engine/process evidence. A caller's
// matching hash does not make a user-writable log an independent engine witness.
fn evidence(path: &Path, digest: Option<&str>) -> Result<Vec<u8>, String> {
    if !absolute(path) || fs::canonicalize(path).map_err(|e| e.to_string())? != path {
        return Err("proof evidence must use a canonical path without symlinks".into());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::NONBLOCK
                | rustix::fs::OFlags::CLOEXEC)
                .bits() as i32,
        );
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 64 * 1024 * 1024 {
        return Err("proof evidence must be a bounded regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = if cfg!(test) {
            rustix::process::getuid().as_raw()
        } else {
            0
        };
        if meta.uid() != owner || meta.mode() & 0o022 != 0 {
            return Err(
                "proof evidence must be privileged-owned and non-writable by other users".into(),
            );
        }
        for parent in path.ancestors().skip(1) {
            let meta = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
            if !meta.is_dir()
                || ![0, owner].contains(&meta.uid())
                || (meta.mode() & 0o022 != 0 && !(meta.uid() == 0 && meta.mode() & 0o1000 != 0))
            {
                return Err("proof evidence parent is not protected".into());
            }
        }
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 * 1024
        || digest.is_some_and(|digest| format!("{:x}", Sha256::digest(&bytes)) != digest)
    {
        return Err("proof witness is oversized or its hash changed".into());
    }
    Ok(bytes)
}
fn proof(root: &Path, p: &Policy, plan: &Plan, path: &Path) -> Result<(), String> {
    let receipt: Proof =
        serde_json::from_slice(&evidence(path, None)?).map_err(|e| e.to_string())?;
    fresh(receipt.captured_unix_s, p.max_proof_age_s)?;
    if receipt.plan_sha256 != plan.plan_sha256
        || receipt.source_commit != p.source_commit
        || receipt.peers.len() != plan.devices.len()
    {
        return Err("runtime proof does not match this plan or its admitted peers".into());
    }
    let completed: Value =
        serde_json::from_str(&witness(root, &receipt.completion)?).map_err(|e| e.to_string())?;
    if completed
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        == 0
        || completed
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err("completion witness has no actual generated tokens/answer".into());
    }
    let before: Value =
        serde_json::from_str(&witness(root, &receipt.cancel_before)?).map_err(|e| e.to_string())?;
    let after: Value =
        serde_json::from_str(&witness(root, &receipt.cancel_after)?).map_err(|e| e.to_string())?;
    let before = before
        .as_array()
        .ok_or("cancellation witness must be a native /slots array")?;
    let after = after
        .as_array()
        .ok_or("cancellation witness must be a native /slots array")?;
    if !before.iter().any(|slot| {
        slot.get("is_processing") == Some(&Value::Bool(true))
            && slot.get("id").is_some()
            && after.iter().any(|a| {
                a.get("id") == slot.get("id") && a.get("is_processing") == Some(&Value::Bool(false))
            })
    }) {
        return Err("native slot witnesses do not show busy-to-idle after cancellation".into());
    }
    let transport = witness(root, &receipt.cancel_transport)?;
    if !transport.contains("data:") || !transport.contains("curl: (28)") {
        return Err("cancellation witness must preserve an interrupted live SSE transport".into());
    }
    let missing = witness(root, &receipt.missing_peer)?;
    if !missing.to_lowercase().contains("failed to connect") {
        return Err("missing-peer witness does not contain a native connection failure".into());
    }
    let allocation = regex::Regex::new(
        r"\[alloc_buffer\].*remote_ptr: 0x[1-9a-fA-F][0-9a-fA-F]*, remote_size: ",
    )
    .map_err(|e| e.to_string())?;
    let graphs = regex::Regex::new(r"\[graph_compute\].*n_nodes: [1-9][0-9]*,")
        .map_err(|e| e.to_string())?;
    let mut seen = BTreeSet::new();
    for peer in receipt.peers {
        if !seen.insert(peer.endpoint)
            || !plan.devices.iter().any(|d| d.endpoint == peer.endpoint)
            || !absolute(&peer.log)
            || !sha(&peer.log_sha256)
        {
            return Err(
                "runtime proof requires unique peers and matching preserved log hashes".into(),
            );
        }
        let log_path = rooted(root, &peer.log);
        let bytes = evidence(&log_path, Some(&peer.log_sha256))?;
        // RPC's native tensor-name diagnostics may contain non-UTF8 bytes; hash
        // the exact preserved bytes, then parse the ASCII command telemetry.
        let log = String::from_utf8_lossy(&bytes);
        let device = plan
            .devices
            .iter()
            .find(|d| d.endpoint == peer.endpoint)
            .ok_or("proof peer is not admitted")?;
        let header = format!(
            "MIOS_RPC_SESSION nonce={} source_commit={} endpoint={} ",
            device.session_id, p.source_commit, peer.endpoint
        );
        let log = log
            .rsplit_once(&header)
            .map(|(_, records)| records)
            .ok_or("RPC log session/source/endpoint does not match fresh device facts")?;
        if !allocation.is_match(log) || !graphs.is_match(log) {
            return Err(
                "preserved worker log has no native positive allocation and graph computation"
                    .into(),
            );
        }
    }
    Ok(())
}
fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path.parent().ok_or("output has no parent")?;
    // /var state directories belong to tmpfiles/StateDirectory, never ad-hoc mkdir.
    if !parent.is_dir() {
        return Err(format!(
            "{} must already exist (declared StateDirectory)",
            parent.display()
        ));
    }
    let mut f = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(f.as_file_mut(), value).map_err(|e| e.to_string())?;
    f.as_file().sync_all().map_err(|e| e.to_string())?;
    f.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}
fn coopmat_verify(root: &Path, p: &Policy) -> Result<Value, String> {
    let config = p
        .vulkan
        .as_object()
        .ok_or("missing [llamacpp.distributed.vulkan]")?;
    let mode = config
        .get("coopmat_mode")
        .and_then(Value::as_str)
        .filter(|mode| ["disabled", "probe", "enabled"].contains(mode))
        .ok_or("invalid coopmat_mode")?;
    let words = config
        .get("probe_command")
        .and_then(Value::as_array)
        .ok_or("Vulkan probe_command must be an array")?;
    let command: Vec<&str> = words
        .iter()
        .map(|word| {
            word.as_str()
                .ok_or("Vulkan probe_command entries must be strings")
        })
        .collect::<Result<_, _>>()?;
    if command.first() != Some(&"ggml-rpc-server") || command.len() < 2 {
        return Err("Vulkan probe must invoke the pinned ggml-rpc-server artifact".into());
    }
    let extensions = config
        .get("probe_extensions")
        .and_then(Value::as_array)
        .ok_or("Vulkan probe_extensions must be an array")?;
    let extensions: Vec<&str> = extensions
        .iter()
        .map(|extension| {
            extension
                .as_str()
                .ok_or("Vulkan probe_extensions entries must be strings")
        })
        .collect::<Result<_, _>>()?;
    if !extensions.contains(&"VK_NV_cooperative_matrix2") {
        return Err("Vulkan coopmat2 probe must include VK_NV_cooperative_matrix2".into());
    }
    let marker = config
        .get("probe_match")
        .and_then(Value::as_str)
        .filter(|marker| !marker.is_empty())
        .ok_or("Vulkan probe_match is missing")?;
    let mut probe = Command::new(rooted(root, &p.artifact_dir).join("ggml-rpc-server"));
    probe.args(command.iter().skip(1));
    let output = capture(&mut probe, p.probe_timeout_s)?;
    let missing: Vec<_> = extensions
        .iter()
        .filter(|extension| !output.contains(**extension))
        .copied()
        .collect();
    if !missing.is_empty() || !output.contains(marker) {
        return Err(format!("Vulkan coopmat2 verification failed: missing extensions {missing:?} or probe marker {marker:?}"));
    }
    Ok(json!({"state":"verified", "backend":"vulkan", "mode":mode,
              "extensions":extensions, "probe_match":marker}))
}

fn replace(mut command: Command) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = &mut command;
        Err("native distributed execution is supported on Linux only".into())
    }
}

pub fn run(action: Action) -> Result<Value, String> {
    let root = match &action {
        Action::CertifyCohort { root, .. }
        | Action::VerifyShared { root, .. }
        | Action::SharedPrepare { root, .. }
        | Action::SharedProof { root, .. }
        | Action::WorkerSession { root }
        | Action::PrimaryProof { root, .. }
        | Action::PrimaryAdmission { root }
        | Action::Capabilities { root, .. }
        | Action::Discover { root }
        | Action::BuildInputs { root }
        | Action::VerifyArtifact { root }
        | Action::CoopmatVerify { root }
        | Action::Worker { root, .. }
        | Action::WorkerPeers { root, .. }
        | Action::Plan { root, .. }
        | Action::Apply { root, .. }
        | Action::Serve { root } => root.clone().unwrap_or_else(|| "/".into()),
    };
    match &action {
        Action::CertifyCohort {
            plan, proof, apply, ..
        } => return sharing::certify(&root, plan, proof, *apply),
        Action::VerifyShared { envelope, .. } => return sharing::verify(&root, envelope),
        Action::SharedProof { apply, .. } => return sharing::produce(&root, *apply),
        Action::SharedPrepare { apply, .. } => return sharing::prepare(&root, *apply),
        Action::WorkerSession { .. } => return sharing::session(&root),
        Action::PrimaryProof { apply, .. } => return primary_proof(&root, *apply),
        Action::PrimaryAdmission { .. } => {
            let data =
                mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?;
            return Ok(json!({"state":"admitted","primary_engine":primary_engine(&data)?}));
        }
        Action::Capabilities { facts, .. } => return capabilities(&root, facts.as_deref()),
        _ => {}
    }
    let (p, rpc_port, http_port, models) = Policy::load(&root)?;
    match action {
        Action::CertifyCohort { .. }
        | Action::VerifyShared { .. }
        | Action::SharedProof { .. }
        | Action::SharedPrepare { .. }
        | Action::WorkerSession { .. }
        | Action::PrimaryProof { .. }
        | Action::PrimaryAdmission { .. }
        | Action::Capabilities { .. } => unreachable!(),
        Action::BuildInputs { .. } => Ok(
            json!({"source_url":p.source_url,"source_commit":p.source_commit,"build_base":p.build_base,"image":p.image,"build_jobs":p.build_jobs,"artifact_dir":p.artifact_dir}),
        ),
        Action::VerifyArtifact { .. } => verify(&root, &p),
        Action::CoopmatVerify { .. } => coopmat_verify(&root, &p),
        Action::Discover { .. } => discover(&root, &p, rpc_port),
        Action::Worker { exec, .. } => worker(&root, &p, rpc_port, exec),
        Action::WorkerPeers { unit, apply, .. } => admit_peers(&root, &p, &unit, apply),
        Action::Plan { facts, sharing, .. } => {
            let plan = checked_plan(&root, &p, rpc_port, http_port, &models, &load_json(&facts)?)?;
            if sharing {
                Ok(json!({"plan_config_sha256":sharing::plan_configuration(&plan)?,"plan":plan}))
            } else {
                serde_json::to_value(plan).map_err(|e| e.to_string())
            }
        }
        Action::Apply {
            facts,
            proof: receipt,
            ..
        } => {
            let result =
                checked_plan(&root, &p, rpc_port, http_port, &models, &load_json(&facts)?)?;
            proof(&root, &p, &result, &receipt)?;
            let value = serde_json::to_value(result).map_err(|e| e.to_string())?;
            write_json(&rooted(&root, &p.route_file), &value)?;
            Ok(value)
        }
        Action::Serve { .. } => {
            if root != Path::new("/") {
                return Err("native distributed serving requires the live root".into());
            }
            let mut facts: Facts = serde_json::from_slice(&evidence(&p.facts_file, None)?)
                .map_err(|e| e.to_string())?;
            if facts.devices.iter().any(|d| d.contract.is_some()) {
                facts = sharing::serving_facts(&root, &p)?;
            }
            let result = checked_plan(&root, &p, rpc_port, http_port, &models, &facts)?;
            if sharing::is_producer(&root)? {
                sharing::certification(&root, &p, &result)?;
            } else {
                proof(&root, &p, &result, &p.proof_file)?;
            }
            // Re-probe the actual device order immediately before starting; a dead peer or changed
            // enumeration must refuse rather than falling back to one local model silently.
            let listing = capture(
                Command::new(p.artifact_dir.join("llama-server")).args([
                    "--rpc",
                    &facts
                        .devices
                        .iter()
                        .map(|d| d.endpoint.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                    "--list-devices",
                ]),
                p.probe_timeout_s,
            )?;
            for device in &facts.devices {
                if !listing.lines().any(|line| {
                    line.trim_start()
                        .starts_with(&format!("{}: {} ", device.device, device.endpoint))
                }) {
                    return Err("native device enumeration changed or a peer is unavailable".into());
                }
            }
            let mut command = Command::new(p.artifact_dir.join("llama-server"));
            command.args(&result.argv).env("GGML_RPC_NO_RDMA", "1");
            replace(command)?;
            Ok(Value::Null)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn policy() -> Policy {
        let data: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        data["llamacpp"]["distributed"].clone().try_into().unwrap()
    }
    #[test]
    fn the_vendor_table_is_read_with_the_lanes_that_give_way() {
        // [llamacpp.distributed].give_way_lanes is MiOS AI's; the engine's own settings still read the whole table.
        assert_eq!(policy().give_way_lanes, ["cpu"]);
    }
    #[test]
    fn policy_accepts_sibling_subtables_and_rejects_missing_or_invalid_required_fields() {
        let mut data: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let dist = data["llamacpp"]["distributed"].as_table_mut().unwrap();
        // Positive control: vendor rpc_workers/vulkan plus a future sibling subtable still parse and validate.
        dist.insert(
            "future_lane".into(),
            toml::Value::Table(toml::map::Map::from_iter([(
                "backend".into(),
                toml::Value::String("vulkan".into()),
            )])),
        );
        let parsed: Policy = toml::Value::Table(dist.clone()).try_into().unwrap();
        parsed.validate().unwrap();

        // Planted negative control 1: invalid engine is rejected by Policy::validate.
        let mut bad_engine = dist.clone();
        bad_engine.insert("engine".into(), toml::Value::String("vllm".into()));
        let bad: Policy = toml::Value::Table(bad_engine).try_into().unwrap();
        assert!(bad.validate().is_err());

        // Planted negative control 2: missing required field still fails deserialization.
        let mut missing_commit = dist.clone();
        missing_commit.remove("source_commit");
        assert!(toml::Value::Table(missing_commit)
            .try_into::<Policy>()
            .is_err());
    }
    pub(super) fn fixture() -> (tempfile::TempDir, Policy, Facts) {
        let root = tempfile::tempdir().unwrap();
        let p = policy();
        let dir = rooted(root.path(), &p.artifact_dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["llama-server", "ggml-rpc-server"] {
            fs::write(dir.join(name), name).unwrap();
        }
        let files: std::collections::BTreeMap<_, _> = ["llama-server", "ggml-rpc-server"]
            .into_iter()
            .map(|name| (name, hash_file(&dir.join(name)).unwrap()))
            .collect();
        fs::write(dir.join("manifest.json"),serde_json::to_vec(&json!({"schema":1,"source_commit":p.source_commit,"backend":"cpu","rpc":true,"target_arch":std::env::consts::ARCH,"required_cpu_features":[],"files":files})).unwrap()).unwrap();
        let model = PathBuf::from("/usr/share/mios/llamacpp/models/test.gguf");
        let path = rooted(root.path(), &model);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = File::create(path).unwrap();
        for value in [0x46554747u32, 3] {
            f.write_all(&value.to_le_bytes()).unwrap();
        }
        f.write_all(&8u64.to_le_bytes()).unwrap();
        f.write_all(&5u64.to_le_bytes()).unwrap();
        fn s(f: &mut File, s: &str) {
            f.write_all(&(s.len() as u64).to_le_bytes()).unwrap();
            f.write_all(s.as_bytes()).unwrap();
        }
        s(&mut f, "general.architecture");
        f.write_all(&8u32.to_le_bytes()).unwrap();
        s(&mut f, "llama");
        s(&mut f, "general.file_type");
        f.write_all(&4u32.to_le_bytes()).unwrap();
        f.write_all(&7u32.to_le_bytes()).unwrap();
        for (key, value) in [
            ("llama.block_count", 8u32),
            ("llama.embedding_length", 256),
            ("llama.context_length", 32768),
        ] {
            s(&mut f, key);
            f.write_all(&4u32.to_le_bytes()).unwrap();
            f.write_all(&value.to_le_bytes()).unwrap();
        }
        for n in 0..8u64 {
            s(&mut f, &format!("blk.{n}.test.weight"));
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&32u64.to_le_bytes()).unwrap();
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&(n * MIB / 8).to_le_bytes()).unwrap();
        }
        let start = f.stream_position().unwrap().div_ceil(32) * 32;
        f.set_len(start + MIB).unwrap();
        let devices = (0..2)
            .map(|n| Device {
                machine: format!("machine-{n}"),
                endpoint: format!("100.64.0.{}:8550", n + 1).parse().unwrap(),
                device: format!("RPC{n}"),
                source_commit: p.source_commit.clone(),
                available_bytes: (p.worker_memory_mib + p.host_reserve_mib) * MIB,
                admitted_bytes: p.worker_memory_mib * MIB,
                backend: "cpu".into(),
                session_id: format!("{n:064x}"),
                session_started_unix_s: now(),
                contract: None,
                observation: None,
            })
            .collect();
        (
            root,
            p,
            Facts {
                captured_unix_s: now(),
                model,
                devices,
            },
        )
    }
    pub(super) fn typed_fixture() -> (tempfile::TempDir, Policy, Facts) {
        let (root, mut p, mut facts) = fixture();
        p.worker_memory_mib = 768;
        p.workspace_mib_per_device = 256;
        p.native_vram_reserve_mib = 1024;
        p.context = 65536;
        p.parallel = 1;
        facts.devices = backends::fixture_devices();
        fs::create_dir(root.path().join("etc")).unwrap();
        fs::write(
            root.path().join("etc/machine-id"),
            &facts.devices[1].machine,
        )
        .unwrap();
        let mut f = File::create(rooted(root.path(), &facts.model)).unwrap();
        for value in [0x46554747u32, 3] {
            f.write_all(&value.to_le_bytes()).unwrap();
        }
        f.write_all(&42u64.to_le_bytes()).unwrap();
        f.write_all(&7u64.to_le_bytes()).unwrap();
        fn string(f: &mut File, value: &str) {
            f.write_all(&(value.len() as u64).to_le_bytes()).unwrap();
            f.write_all(value.as_bytes()).unwrap();
        }
        string(&mut f, "general.architecture");
        f.write_all(&8u32.to_le_bytes()).unwrap();
        string(&mut f, "granite");
        for (key, value) in [
            ("general.file_type", 15u32),
            ("granite.block_count", 40),
            ("granite.embedding_length", 4096),
            ("granite.context_length", 131072),
            ("granite.attention.head_count", 32),
            ("granite.attention.head_count_kv", 8),
        ] {
            string(&mut f, key);
            f.write_all(&4u32.to_le_bytes()).unwrap();
            f.write_all(&value.to_le_bytes()).unwrap();
        }
        let names = std::iter::once("token_embd.weight".to_string())
            .chain(std::iter::once("output.weight".to_string()))
            .chain((0..40).map(|n| format!("blk.{n}.test.weight")));
        for (index, name) in names.enumerate() {
            string(&mut f, &name);
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&32u64.to_le_bytes()).unwrap();
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&(index as u64 * 65536).to_le_bytes()).unwrap();
        }
        let start = f.stream_position().unwrap().div_ceil(32) * 32;
        f.set_len(start + 42 * 65536).unwrap();
        (root, p, facts)
    }
    pub(super) fn make_plan(root: &Path, p: &Policy, facts: &Facts) -> Result<Plan, String> {
        plan(
            root,
            p,
            8550,
            8530,
            Path::new("/usr/share/mios/llamacpp/models"),
            facts,
        )
    }
    #[test]
    fn matched_pair_and_ordered_native_split() {
        let (r, p, f) = fixture();
        let x = make_plan(r.path(), &p, &f).unwrap();
        assert_eq!(x.devices[0].device, "RPC0");
        assert!(x.argv.windows(2).any(|a| a == ["--device", "RPC0,RPC1"]));
        assert!(x
            .argv
            .windows(2)
            .any(|a| a == ["--rpc", "100.64.0.1:8550,100.64.0.2:8550"]));
        assert!(x.argv.windows(2).any(|a| a == ["--split-mode", "layer"]));
        assert!(x.required_bytes > MIB);
    }
    #[test]
    fn the_vocabulary_scores_never_cross_the_network() {
        let (r, p, f) = fixture();
        let x = make_plan(r.path(), &p, &f).unwrap();
        let pattern = x
            .argv
            .windows(2)
            .find(|a| a[0] == "--override-tensor")
            .and_then(|a| a[1].strip_suffix("=CPU"))
            .map(|v| regex::Regex::new(v).unwrap())
            .unwrap();
        for host in ["output.weight", "output_norm.weight", "token_embd.weight"] {
            assert!(pattern.is_match(host), "{host}");
        }
        // Attention layers have an output, too. They belong to the workers.
        for worker in ["blk.3.attn_output.weight", "blk.3.ffn_gate_exps.weight"] {
            assert!(!pattern.is_match(worker), "{worker}");
        }
        assert!(x.argv.windows(2).any(|a| a == ["--flash-attn", "on"]));
        // Copies of a hybrid model's state cross it, too: only as many as the settings say.
        assert!(x
            .argv
            .windows(2)
            .any(|a| a == ["--ctx-checkpoints", &p.context_checkpoints.to_string()]));
    }
    #[test]
    fn weights_count_once_and_the_cache_as_q8() {
        let (r, p, f) = fixture();
        let size = fs::metadata(rooted(r.path(), &f.model)).unwrap().len();
        let x = make_plan(r.path(), &p, &f).unwrap();
        // 8 layers, K and V of 256 values each, 34 bytes for 32 values
        assert_eq!(x.required_bytes, size + 8 * 512 * p.context / 32 * 34);
    }
    #[test]
    fn a_worker_uses_the_room_that_is_free() {
        let (_r, p, _f) = fixture();
        let all = p.host_reserve_mib + p.worker_memory_mib;
        assert_eq!(worker_budget_mib(all + 999, &p), Ok(p.worker_memory_mib));
        assert_eq!(
            worker_budget_mib(all - 999, &p),
            Ok(p.worker_memory_mib - 999)
        );
        assert!(worker_budget_mib(p.host_reserve_mib + 100, &p).is_err());
    }
    #[test]
    fn only_the_owners_other_nodes_reach_the_worker() {
        let data: toml::Value = "[nodes.a]\nendpoint='http://100.64.0.1:8520/v1'\n[nodes.b]\nendpoint='http://blade.net.ts.net:8520/v1'\n[nodes.c]\nendpoint='http://100.64.0.3:8520/v1'\n[nodes.d]\nendpoint='http://100.64.0.4:8520/v1'\n".parse().unwrap();
        let mesh = json!({"Self":{"UserID":7,"TailscaleIPs":["100.64.0.9"]},"Peer":{
            "a":{"UserID":7,"TailscaleIPs":["100.64.0.1","fd7a::1"]},
            "b":{"UserID":7,"DNSName":"Blade.net.ts.net.","TailscaleIPs":["100.64.0.2"]},
            "tagged":{"UserID":7,"Tags":["tag:ci"],"TailscaleIPs":["100.64.0.3"]},
            "shared":{"UserID":8,"TailscaleIPs":["100.64.0.4"]},
            "phone":{"UserID":7,"TailscaleIPs":["100.64.0.5"]}}});
        let ips =
            |list: &[&str]| -> Vec<Ipv4Addr> { list.iter().map(|v| v.parse().unwrap()).collect() };
        assert_eq!(
            worker_peers(&mesh, &data),
            ips(&["100.64.0.1", "100.64.0.2"])
        );
        assert!(worker_peers(&json!({}), &data).is_empty());
    }
    #[test]
    fn telemetry_changes_re_admit_without_changing_reserved_plan() {
        let (r, p, mut f) = fixture();
        let first = make_plan(r.path(), &p, &f).unwrap();
        f.devices[0].available_bytes += MIB;
        assert_eq!(
            first.plan_sha256,
            make_plan(r.path(), &p, &f).unwrap().plan_sha256
        );
        f.devices[0].admitted_bytes -= MIB;
        assert_ne!(
            first.plan_sha256,
            make_plan(r.path(), &p, &f).unwrap().plan_sha256
        );
    }
    #[test]
    fn refuses_forged_artifact() {
        let (r, p, f) = fixture();
        fs::write(
            rooted(r.path(), &p.artifact_dir).join("llama-server"),
            "changed",
        )
        .unwrap();
        assert!(make_plan(r.path(), &p, &f)
            .unwrap_err()
            .contains("hash mismatch"));
    }
    #[test]
    fn refuses_wrong_source_order_and_public_endpoint() {
        let (r, p, mut f) = fixture();
        f.devices[1].source_commit = "0".repeat(40);
        assert!(make_plan(r.path(), &p, &f).is_err());
        f.devices[1].source_commit = p.source_commit.clone();
        f.devices[1].device = "RPC9".into();
        assert!(make_plan(r.path(), &p, &f).is_err());
        f.devices[1].device = "RPC1".into();
        f.devices[1].endpoint = "0.0.0.0:8550".parse().unwrap();
        assert!(make_plan(r.path(), &p, &f).is_err());
    }
    #[test]
    fn refuses_single_machine_and_stale_facts() {
        let (r, p, mut f) = fixture();
        f.devices[1].machine = f.devices[0].machine.clone();
        assert!(make_plan(r.path(), &p, &f)
            .unwrap_err()
            .contains("distinct physical"));
        f.devices[1].machine = "other".into();
        f.captured_unix_s = 0;
        assert!(make_plan(r.path(), &p, &f).unwrap_err().contains("stale"));
    }
    #[test]
    fn refuses_overcommit_and_context_overflow() {
        let (r, mut p, mut f) = fixture();
        f.devices[1].available_bytes = 512 * MIB;
        assert!(make_plan(r.path(), &p, &f)
            .unwrap_err()
            .contains("available memory"));
        f.devices[1].available_bytes = 4096 * MIB;
        p.context = 65536;
        assert!(make_plan(r.path(), &p, &f)
            .unwrap_err()
            .contains("context_length"));
    }
    #[test]
    fn host_reserve_is_required_on_every_remote_worker() {
        let (r, p, mut f) = fixture();
        f.devices[0].available_bytes -= 1;
        assert!(make_plan(r.path(), &p, &f)
            .unwrap_err()
            .contains("host reserve"));
    }
    pub(super) fn receipt(root: &Path, p: &Policy, plan: &Plan) -> PathBuf {
        let dir = root.join("proof");
        fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, text: &str| {
            let path = dir.join(name);
            fs::write(&path, text).unwrap();
            json!({"path":format!("/proof/{name}"),"sha256":hash_file(&path).unwrap()})
        };
        let peers:Vec<_>=plan.devices.iter().enumerate().map(|(n,d)|{let name=format!("worker-{n}.log");let text=format!("MIOS_RPC_SESSION nonce={} source_commit={} endpoint={} pid=1 started_unix_s={}\n[alloc_buffer] device: 0, size: 1 MiB -> remote_ptr: 0x1234, remote_size: 1 MiB\n[graph_compute] device: 0, uid: 1, n_nodes: 3, n_tensors: 5\n",d.session_id,p.source_commit,d.endpoint,now());let log=put(&name,&text);json!({"endpoint":d.endpoint,"log":log["path"],"log_sha256":log["sha256"]})}).collect();
        let value = json!({"captured_unix_s":now(),"plan_sha256":plan.plan_sha256,"source_commit":p.source_commit,"completion":put("completion.json",r#"{"usage":{"completion_tokens":2},"choices":[{"message":{"content":"Hello"}}]}"#),"cancel_before":put("before.json",r#"[{"id":0,"is_processing":true}]"#),"cancel_after":put("after.json",r#"[{"id":0,"is_processing":false}]"#),"cancel_transport":put("cancel.log","data: {stream}\ncurl: (28) Operation timed out\n"),"missing_peer":put("missing.log","connect_to_endpoint: failed to connect to unavailable peer\n"),"peers":peers});
        let path = dir.join("receipt.json");
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        path
    }
    #[test]
    fn evidence_derives_native_counters_and_rejects_forged_flags() {
        let (r, p, f) = fixture();
        let plan = make_plan(r.path(), &p, &f).unwrap();
        let path = receipt(r.path(), &p, &plan);
        proof(r.path(), &p, &plan, &path).unwrap();
        let mut value: Value = load_json(&path).unwrap();
        value["cancel_released"] = json!(true);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(proof(r.path(), &p, &plan, &path)
            .unwrap_err()
            .contains("unknown field"));
    }
    #[test]
    fn refuses_changed_log_and_zero_allocation() {
        let (r, p, f) = fixture();
        let plan = make_plan(r.path(), &p, &f).unwrap();
        let path = receipt(r.path(), &p, &plan);
        let log = r.path().join("proof/worker-0.log");
        let content = fs::read_to_string(&log).unwrap().replace("0x1234", "0x0");
        fs::write(&log, content).unwrap();
        assert!(proof(r.path(), &p, &plan, &path).is_err());
        let mut value: Value = load_json(&path).unwrap();
        value["peers"][0]["log_sha256"] = json!(hash_file(&log).unwrap());
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(proof(r.path(), &p, &plan, &path)
            .unwrap_err()
            .contains("positive allocation"));
    }
    #[test]
    fn refuses_replayed_session() {
        let (r, p, f) = fixture();
        let mut plan = make_plan(r.path(), &p, &f).unwrap();
        let path = receipt(r.path(), &p, &plan);
        plan.devices[0].session_id = "a".repeat(64);
        assert!(proof(r.path(), &p, &plan, &path)
            .unwrap_err()
            .contains("session/source/endpoint"));
    }
    #[cfg(unix)]
    #[test]
    fn untrusted_evidence_and_symlinks_are_rejected_even_with_matching_hashes() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let (r, p, f) = fixture();
        let plan = make_plan(r.path(), &p, &f).unwrap();
        let path = receipt(r.path(), &p, &plan);
        let log = r.path().join("proof/worker-0.log");
        fs::set_permissions(&log, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(proof(r.path(), &p, &plan, &path)
            .unwrap_err()
            .contains("non-writable"));
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
        let target = r.path().join("proof/worker-actual.log");
        fs::rename(&log, &target).unwrap();
        symlink(target, &log).unwrap();
        assert!(proof(r.path(), &p, &plan, &path)
            .unwrap_err()
            .contains("without symlinks"));
    }
    #[test]
    fn zero_node_graph_is_not_native_compute_proof() {
        let (r, p, f) = fixture();
        let plan = make_plan(r.path(), &p, &f).unwrap();
        let path = receipt(r.path(), &p, &plan);
        let log = r.path().join("proof/worker-0.log");
        fs::write(
            &log,
            fs::read_to_string(&log)
                .unwrap()
                .replace("n_nodes: 3,", "n_nodes: 0,"),
        )
        .unwrap();
        let mut value: Value = load_json(&path).unwrap();
        value["peers"][0]["log_sha256"] = json!(hash_file(&log).unwrap());
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(proof(r.path(), &p, &plan, &path)
            .unwrap_err()
            .contains("graph computation"));
    }
    #[test]
    fn online_mesh_discovery_is_exact_and_excludes_public_addresses() {
        let data = json!({"Self":{"Online":true,"TailscaleIPs":["100.64.0.2"]},"Peer":{"a":{"Online":true,"TailscaleIPs":["100.64.0.1","192.168.1.1"]},"b":{"Online":false,"TailscaleIPs":["100.64.0.3"]}}});
        assert_eq!(
            mesh_ips(&data, false),
            vec![
                "100.64.0.1".parse::<Ipv4Addr>().unwrap(),
                "100.64.0.2".parse().unwrap()
            ]
        );
        assert_eq!(mesh_ips(&data, true).len(), 1);
    }
}

#[cfg(test)]
mod engine_policy_tests {
    use super::*;
    fn policy() -> EnginePolicy {
        EnginePolicy {
            primary: "llamacpp".into(),
            supplementary: "sglang".into(),
            supplementary_min_local_gpus: 2,
            primary_receipt_file: "/run/mios/inference/primary-heavy.json".into(),
            primary_receipt_max_age_s: 120,
            primary_probe_interval_s: 30,
        }
    }
    fn gpu(id: &str, machine: &str, backend: &str) -> ComputeCapability {
        ComputeCapability {
            machine: machine.into(),
            physical_id: id.into(),
            identity: format!("physical-{id}"),
            kind: "gpu".into(),
            backend: backend.into(),
            native_probe: true,
            sglang_probe: true,
            compatibility_group: "independently-proven-group".into(),
        }
    }
    fn select(devices: Vec<ComputeCapability>) -> Value {
        engine_policy(
            &policy(),
            &CapabilityFacts {
                captured_unix_s: now(),
                machine: "this-blade".into(),
                devices,
            },
        )
        .unwrap()
    }
    #[test]
    fn one_local_gpu_and_remote_gpu_never_admit_sglang() {
        let result = select(vec![
            gpu("a", "this-blade", "cuda"),
            gpu("b", "another-blade", "cuda"),
        ]);
        assert_eq!(result["primary_engine"], "llamacpp");
        assert!(result["supplementary_engine"].is_null());
    }
    #[test]
    fn mixed_vendors_and_duplicate_physical_ids_do_not_qualify() {
        assert!(select(vec![
            gpu("a", "this-blade", "cuda"),
            gpu("b", "this-blade", "hip")
        ])["supplementary_engine"]
            .is_null());
        assert!(select(vec![
            gpu("a", "this-blade", "cuda"),
            gpu("a", "this-blade", "cuda")
        ])["supplementary_engine"]
            .is_null());
    }
    #[test]
    fn two_proven_compatible_local_gpus_only_add_a_supplement() {
        let result = select(vec![
            gpu("a", "this-blade", "cuda"),
            gpu("b", "this-blade", "cuda"),
        ]);
        assert_eq!(result["primary_engine"], "llamacpp");
        assert_eq!(result["supplementary_engine"], "sglang");
    }
    #[test]
    fn unsupported_tpu_keeps_identity_and_cpu_fallback() {
        let mut d = gpu("tpu", "this-blade", "cpu");
        d.kind = "tpu".into();
        d.identity = "Physical TPU device".into();
        let result = select(vec![d]);
        assert_eq!(result["fallback_backend"], "cpu");
        assert_eq!(
            result["devices"][0]["device"]["identity"],
            "Physical TPU device"
        );
        assert_eq!(result["devices"][0]["llamacpp_supported"], false);
    }
    #[test]
    fn unproven_npu_or_sglang_is_not_activated() {
        let mut npu = gpu("npu", "this-blade", "openvino");
        npu.kind = "npu".into();
        npu.native_probe = false;
        assert_eq!(select(vec![npu])["devices"][0]["llamacpp_supported"], false);
        let mut b = gpu("b", "this-blade", "cuda");
        b.sglang_probe = false;
        assert!(select(vec![gpu("a", "this-blade", "cuda"), b])["supplementary_engine"].is_null());
    }
}

#[cfg(test)]
mod primary_policy_tests {
    use super::*;
    #[test]
    fn primary_selector_refuses_legacy_profiles_without_deleting_them() {
        for engine in ["vllm", "sglang"] {
            let data: toml::Value = format!("[ai]\nheavy_engine=\"{engine}\"\n")
                .parse()
                .unwrap();
            let before = data.clone();
            assert!(primary_engine(&data).unwrap_err().contains("migrate"));
            assert_eq!(data, before);
        }
        for engine in ["auto", "llamacpp", "llamacpp-vulkan"] {
            let data: toml::Value = format!("[ai]\nheavy_engine=\"{engine}\"\n")
                .parse()
                .unwrap();
            assert_eq!(primary_engine(&data).unwrap(), engine);
        }
    }
    #[test]
    fn primary_proof_and_admission_bypass_upfront_distributed_policy_load() {
        let root = tempfile::tempdir().unwrap();
        let ssot = root.path().join("usr/share/mios/mios.toml");
        fs::create_dir_all(ssot.parent().unwrap()).unwrap();
        // Planted broken [llamacpp.distributed] (missing required fields + invalid engine).
        fs::write(
            &ssot,
            "[ai]\nheavy_engine = \"auto\"\n[llamacpp.distributed]\nengine = \"broken\"\n",
        )
        .unwrap();

        // Positive control 1: PrimaryAdmission succeeds without loading Policy.
        let admitted = run(Action::PrimaryAdmission {
            root: Some(root.path().to_path_buf()),
        })
        .unwrap();
        assert_eq!(admitted["state"], "admitted");
        assert_eq!(admitted["primary_engine"], "auto");

        // Positive control 2: PrimaryProof dispatches into primary_proof (hitting its live-root guard)
        // rather than failing upfront in Policy::load before primary_proof can invalidate receipts.
        let proof_err = run(Action::PrimaryProof {
            root: Some(root.path().to_path_buf()),
            apply: true,
        })
        .unwrap_err();
        assert!(
            proof_err.contains("requires the live root"),
            "unexpected error: {proof_err}"
        );

        // Planted negative control: retired heavy_engine is still refused by PrimaryAdmission.
        fs::write(
            &ssot,
            "[ai]\nheavy_engine = \"vllm\"\n[llamacpp.distributed]\nengine = \"broken\"\n",
        )
        .unwrap();
        let retired_err = run(Action::PrimaryAdmission {
            root: Some(root.path().to_path_buf()),
        })
        .unwrap_err();
        assert!(
            retired_err.contains("migrate"),
            "unexpected error: {retired_err}"
        );
    }
    #[test]
    fn primary_proof_apply_invalidates_stale_receipts_and_check_mode_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let ep = EnginePolicy {
            primary: "llamacpp".into(),
            supplementary: "sglang".into(),
            supplementary_min_local_gpus: 2,
            primary_receipt_file: "/run/mios/inference/primary-heavy.json".into(),
            primary_receipt_max_age_s: 120,
            primary_probe_interval_s: 30,
        };
        let data: toml::Value = "[llamacpp]\nheavy_proof_dir = \"/run/mios/inference/mesh\"\n"
            .parse()
            .unwrap();
        let receipt = rooted(root.path(), &ep.primary_receipt_file);
        let shared = rooted(
            root.path(),
            Path::new("/run/mios/inference/mesh/primary.json"),
        );
        fs::create_dir_all(shared.parent().unwrap()).unwrap();
        fs::write(&receipt, r#"{"stale":true}"#).unwrap();
        fs::write(&shared, r#"{"stale":true}"#).unwrap();

        // Planted negative control: check mode (apply=false) fails closed and preserves files.
        let err = finalize_primary_proof(
            root.path(),
            &data,
            &ep,
            false,
            Err("no independently admitted native primary GPU backend".into()),
        )
        .unwrap_err();
        assert!(err.contains("no independently admitted"));
        assert!(receipt.exists());
        assert!(shared.exists());

        // Positive control 1: apply mode invalidates both stale receipts and exits Ok/unverified
        // so the 30s oneshot timer never loops in systemd failed state.
        let report = finalize_primary_proof(
            root.path(),
            &data,
            &ep,
            true,
            Err("no independently admitted native primary GPU backend".into()),
        )
        .unwrap();
        assert_eq!(report["state"], "unverified");
        assert_eq!(report["receipt_invalidated"], true);
        assert!(report["reason"]
            .as_str()
            .unwrap()
            .contains("no independently admitted"));
        assert!(!receipt.exists());
        assert!(!shared.exists());

        // Positive control 2: idempotent when receipts are already absent.
        let second = finalize_primary_proof(
            root.path(),
            &data,
            &ep,
            true,
            Err("primary container is not running".into()),
        )
        .unwrap();
        assert_eq!(second["state"], "unverified");
        assert_eq!(second["receipt_invalidated"], true);
    }
}

#[cfg(test)]
mod primary_provenance_tests {
    use super::*;
    #[test]
    fn gpu_load_is_kept_for_one_process_when_the_log_is_gone() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("primary-load.json");
        let process = |start_ticks| sharing::Process {
            machine_id: "m".into(),
            boot_id: "b".into(),
            process_id: 7,
            start_ticks,
            executable_sha256: "e".into(),
        };
        let log = || {
            Ok("load_tensors: offloaded 41/41 layers to GPU\nload_tensors:        CUDA0 model buffer size =  4835.12 MiB\n".to_string())
        };
        let gone = || Ok("slot release: id 0".to_string());
        let load = gpu_load(&file, process(1), "CUDA0", true, log).unwrap();
        assert_eq!(
            (load.layers, load.buffer_bytes),
            (41, (4835.12 * MIB as f64) as u64)
        );
        assert_eq!(
            gpu_load(&file, process(1), "CUDA0", true, gone).unwrap(),
            load
        );
        assert!(gpu_load(&file, process(2), "CUDA0", true, gone).is_err());
        let cpu_only = || {
            Ok(
                "offloaded 41/41 layers to GPU\nCPU_Mapped model buffer size = 4835.12 MiB"
                    .to_string(),
            )
        };
        assert!(gpu_load(&file, process(3), "CUDA0", true, cpu_only).is_err());
    }
    #[test]
    fn actual_native_source_matches_image_not_the_unrelated_rpc_pair() {
        let labels = json!({"org.opencontainers.image.source":"https://github.com/ggml-org/llama.cpp","org.opencontainers.image.revision":"785322d17f2d51e5185cf996a1f4e46d87640841"});
        assert_eq!(
            native_source(
                "version: 0.8.0-dev (build 12033, commit 785322d17)",
                &labels
            )
            .unwrap(),
            "785322d17f2d51e5185cf996a1f4e46d87640841"
        );
        assert!(native_source("version: build 12888, commit 713fee7fb", &labels).is_err());
        assert!(native_source("generic OpenAI model server", &labels).is_err());
        assert!(native_source("commit 785322d17", &json!({})).is_err());
    }
}

#[cfg(test)]
mod actual_quant_tests {
    use super::*;
    #[test]
    fn stale_q4_blob_under_the_registered_q8_micro_alias_is_refused() {
        let data: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        assert!(actual_quant_floor(&data, "lfm2-700m.gguf", 7).is_ok());
        assert!(actual_quant_floor(&data, "lfm2-700m.gguf", 15)
            .unwrap_err()
            .contains("below the tool-safe floor"));
        assert!(actual_quant_floor(&data, "granite-4.1-8b.gguf", 15).is_ok());
        assert!(actual_quant_floor(&data, "unknown.gguf", 7).is_err());
        assert!(actual_quant_floor(&data, "lfm2-700m.gguf", 1024).is_err());
    }
}
