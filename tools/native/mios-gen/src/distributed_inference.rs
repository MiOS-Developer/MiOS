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

#[derive(Subcommand, Debug)]
pub enum Action {
    /// Attest the actual running primary native process; --apply writes the short-lived root receipt.
    PrimaryProof { #[arg(long)] root: Option<PathBuf>, #[arg(long)] apply: bool },
    /// Refuse retired primary-engine profiles while preserving their configuration.
    PrimaryAdmission { #[arg(long)] root: Option<PathBuf> },
    /// Evaluate the global llama.cpp-primary policy against explicit local backend probes.
    Capabilities { #[arg(long)] root: Option<PathBuf>, #[arg(long)] facts: Option<PathBuf> },
    /// Discover online mesh peers and RPC devices. Unknown artifact provenance stays unverified.
    Discover { #[arg(long)] root: Option<PathBuf> },
    /// Show validated producer inputs; does not build or install anything.
    BuildInputs { #[arg(long)] root: Option<PathBuf> },
    /// Verify the installed exact-source engine manifest and every executable hash.
    VerifyArtifact { #[arg(long)] root: Option<PathBuf> },
    /// Admit the CPU RPC worker; --exec replaces this process with the native worker.
    Worker { #[arg(long)] root: Option<PathBuf>, #[arg(long)] exec: bool },
    /// Plan one genuinely sharded model from fresh, provisioner-verified device facts.
    Plan { #[arg(long)] root: Option<PathBuf>, #[arg(long)] facts: PathBuf },
    /// Write a route only after checking a matching two-machine runtime proof.
    Apply { #[arg(long)] root: Option<PathBuf>, #[arg(long)] facts: PathBuf, #[arg(long)] proof: PathBuf },
    /// Admit and execute the proof-gated, loopback OpenAI llama-server.
    Serve { #[arg(long)] root: Option<PathBuf> },
}

#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct EnginePolicy { primary:String, supplementary:String, supplementary_min_local_gpus:usize, primary_receipt_file:PathBuf, primary_receipt_max_age_s:u64, primary_probe_interval_s:u64 }
pub fn primary_engine(data:&toml::Value)->Result<String,String>{
    if let Some(policy)=data.get("ai").and_then(|x|x.get("engine_policy")){
        if policy.get("primary").and_then(toml::Value::as_str)!=Some("llamacpp")||policy.get("supplementary").and_then(toml::Value::as_str)!=Some("sglang")||policy.get("supplementary_min_local_gpus").and_then(toml::Value::as_integer).is_none_or(|n|n<2){return Err("engine policy must keep llama.cpp primary and restrict SGLang to a proven local multi-GPU supplement".into());}
    }
    let engine=data.get("ai").and_then(|x|x.get("heavy_engine")).and_then(toml::Value::as_str).ok_or("missing ai.heavy_engine")?;
    if !["auto","llamacpp","llamacpp-vulkan"].contains(&engine){return Err(format!("ai.heavy_engine={engine:?} is not an admitted primary llama.cpp profile; preserve legacy configuration and migrate the primary selector to auto, llamacpp or llamacpp-vulkan. SGLang is supplementary only after independent multi-GPU admission on one Blade; vLLM is not deployed."));}
    Ok(engine.into())
}
#[derive(Debug,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComputeCapability {
    pub machine:String, pub physical_id:String, pub identity:String, pub kind:String,
    pub backend:String, pub native_probe:bool, pub sglang_probe:bool, pub compatibility_group:String,
}
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct CapabilityFacts { captured_unix_s:u64, machine:String, devices:Vec<ComputeCapability> }
fn engine_policy(policy:&EnginePolicy,facts:&CapabilityFacts)->Result<Value,String>{
    if policy.primary!="llamacpp"||policy.supplementary!="sglang"||policy.supplementary_min_local_gpus<2||!absolute(&policy.primary_receipt_file)||policy.primary_receipt_max_age_s==0||policy.primary_receipt_max_age_s>300||policy.primary_probe_interval_s==0||policy.primary_probe_interval_s>=policy.primary_receipt_max_age_s{return Err("engine policy requires llama.cpp primary, bounded proof freshness and SGLang supplementary only for >=2 compatible local GPUs".into());}
    fresh(facts.captured_unix_s,120)?;
    let supported=["cpu","cuda","vulkan","hip","metal","sycl","cann","hexagon","openvino"];
    let mut groups:std::collections::BTreeMap<(&str,&str),BTreeSet<&str>>=std::collections::BTreeMap::new();
    let devices:Vec<_>=facts.devices.iter().map(|d|{
        let kind_matches=match d.kind.as_str(){"cpu"=>d.backend=="cpu","gpu"=>["cuda","vulkan","hip","metal","sycl","openvino"].contains(&d.backend.as_str()),"npu"=>["cann","hexagon","openvino"].contains(&d.backend.as_str()),_=>false};
        let admitted=d.native_probe&&kind_matches&&supported.contains(&d.backend.as_str());
        if admitted&&d.kind=="gpu"&&d.machine==facts.machine&&d.sglang_probe&&["cuda","hip"].contains(&d.backend.as_str())&&!d.compatibility_group.is_empty()&&!d.physical_id.is_empty(){groups.entry((&d.backend,&d.compatibility_group)).or_default().insert(&d.physical_id);}
        json!({"device":d,"llamacpp_supported":admitted,"state":if admitted{"proven_native_backend"}else{"unsupported_unproven_backend"}})
    }).collect();
    let supplementary=groups.values().any(|devices|devices.len()>=policy.supplementary_min_local_gpus);
    Ok(json!({"primary_engine":"llamacpp","supplementary_engine":if supplementary{Some("sglang")}else{None},"supplementary_reason":if supplementary{"compatible independently-probed GPUs on this one Blade"}else{"requires at least two locally compatible GPU devices and independent SGLang proof; mesh peers do not count"},"fallback_backend":"cpu","devices":devices,"unsupported_accelerators":"An NPU/TPU name alone proves no llama.cpp backend. Preserve identity and report unsupported until its actual backend/device probe succeeds."}))
}

fn primary_proof(root:&Path,apply:bool)->Result<Value,String>{
    if root!=Path::new("/"){return Err("primary process proof requires the live root".into());}
    let data=mios_resolver::resolve_merged(Some(root),false).map_err(|e|e.to_string())?;
    let ep:EnginePolicy=data.get("ai").and_then(|x|x.get("engine_policy")).ok_or("missing ai.engine_policy")?.clone().try_into().map_err(|e|format!("engine policy: {e}"))?;
    let result=(||{
        primary_engine(&data)?;
        let (p,_,_,_)=Policy::load(root)?;
        let admitted=crate::gpu_topology::heavy_backend_plan(root,&data)?;
        let backend=admitted.get("backend").and_then(Value::as_str).filter(|v|["cuda","vulkan"].contains(v)).ok_or("no independently admitted native primary GPU backend")?;
        let device=admitted.get("device").and_then(Value::as_str).filter(|v|!v.is_empty()).ok_or("native GPU admission lacks an actual device")?;
        let inspect:Value=serde_json::from_str(&capture(Command::new("podman").args(["container","inspect","mios-llm-heavy"]),p.probe_timeout_s)?).map_err(|e|e.to_string())?;
        let item=inspect.as_array().and_then(|v|v.first()).ok_or("primary container inspection is empty")?;
        let pid=item.pointer("/State/Pid").and_then(Value::as_u64).filter(|v|*v>0).ok_or("primary native container is not running")?;
        if item.pointer("/State/Running").and_then(Value::as_bool)!=Some(true){return Err("primary container is not running".into());}
        let proc=PathBuf::from(format!("/proc/{pid}"));
        let executable=hash_file(&proc.join("exe"))?;
        if executable!=hash_file(&proc.join("root/app/llama-server"))?{return Err("running primary executable does not match the container's native llama-server".into());}
        let argv=fs::read(proc.join("cmdline")).map_err(|e|e.to_string())?;
        let argv:Vec<_>=argv.split(|v|*v==0).filter_map(|v|std::str::from_utf8(v).ok()).collect();
        let get=|key:&str|argv.windows(2).find_map(|v|(v[0]==key).then_some(v[1]));
        let model=data.get("nodes").and_then(|v|v.get("local-heavy")).and_then(|v|v.get("model")).and_then(toml::Value::as_str).ok_or("missing primary served model")?;
        let port=get("--port").and_then(|s|s.parse::<u16>().ok()).ok_or("native primary process lacks its concrete port")?;
        let configured=data.get("ports").and_then(|v|v.get("llm_heavy")).and_then(toml::Value::as_integer).ok_or("missing primary port")?+data.get("ports").and_then(|v|v.get("stack_id")).and_then(toml::Value::as_integer).unwrap_or(0)*10000;
        if i64::from(port)!=configured||get("--alias")!=Some(model)||get("--device")!=Some(device){return Err("native primary process port/model/device does not match admitted configuration".into());}
        let version=capture(Command::new("podman").args(["exec","mios-llm-heavy","/app/llama-server","--version"]),p.probe_timeout_s)?;
        let image_id=item.get("Image").and_then(Value::as_str).ok_or("missing primary image identity")?;
        let image:Value=serde_json::from_str(&capture(Command::new("podman").args(["image","inspect",image_id]),p.probe_timeout_s)?).map_err(|e|e.to_string())?;
        let labels=image.as_array().and_then(|rows|rows.first()).and_then(|image|image.pointer("/Config/Labels")).ok_or("primary image has no native source provenance")?;
        let source=native_source(&version,labels)?;
        let logs=capture(Command::new("podman").args(["logs","--tail","2000","mios-llm-heavy"]),p.probe_timeout_s)?;
        let offload=regex::Regex::new(r"offloaded ([1-9][0-9]*)/[0-9]+ layers to GPU").map_err(|e|e.to_string())?;
        let gpu_layers=offload.captures_iter(&logs).last().and_then(|v|v.get(1)).and_then(|v|v.as_str().parse::<u64>().ok()).ok_or("native primary has no witnessed positive GPU layer offload")?;
        let buffer=regex::Regex::new(&format!(r"{}.*model buffer size\s*=\s*([0-9.]+)\s*MiB",regex::escape(device))).map_err(|e|e.to_string())?;
        let gpu_buffer=buffer.captures_iter(&logs).last().and_then(|v|v.get(1)).and_then(|v|v.as_str().parse::<f64>().ok()).filter(|v|v.is_finite()&&*v>0.0).ok_or("native primary has no witnessed positive native GPU model buffer")?;
        let endpoint=format!("http://127.0.0.1:{port}/v1");
        capture(Command::new("curl").args(["--fail","--silent","--show-error","--max-time","5",&format!("http://127.0.0.1:{port}/health")]),p.probe_timeout_s)?;
        let catalog:Value=serde_json::from_str(&capture(Command::new("curl").args(["--fail","--silent","--show-error","--max-time","5",&format!("{endpoint}/models")]),p.probe_timeout_s)?).map_err(|e|e.to_string())?;
        if !catalog.get("data").and_then(Value::as_array).is_some_and(|rows|rows.iter().any(|row|row.get("id").and_then(Value::as_str)==Some(model))){return Err("native primary served model is not present on its bound endpoint".into());}
        if ep.primary_receipt_max_age_s==0||ep.primary_receipt_max_age_s>300||!absolute(&ep.primary_receipt_file){return Err("invalid primary proof lifetime or destination".into());}
        Ok(json!({"schema":1,"engine":"llamacpp","backend":backend,"endpoint":endpoint,"endpoint_aliases":[format!("http://localhost:{port}/v1")],"model":model,"captured_unix_s":now(),"expires_unix_s":now()+ep.primary_receipt_max_age_s,"container_id":item.get("Id").and_then(Value::as_str).ok_or("missing container identity")?,"image_id":image_id,"process_id":pid,"executable_sha256":executable,"source_commit":source,"actual_native_device":device,"native_gpu_layers":gpu_layers,"native_gpu_buffer_bytes":(gpu_buffer*MIB as f64) as u64}))
    })();
    if apply {
        match &result{
            Ok(value)=>{write_json(&ep.primary_receipt_file,value)?;#[cfg(unix)]{use std::os::unix::fs::PermissionsExt;fs::set_permissions(&ep.primary_receipt_file,fs::Permissions::from_mode(0o644)).map_err(|e|e.to_string())?;}},
            Err(_)=>{match fs::remove_file(&ep.primary_receipt_file){Ok(())=>{},Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},Err(e)=>return Err(e.to_string())}},
        }
    }
    if apply { match result { Ok(value)=>Ok(value),Err(reason)=>Ok(json!({"state":"unverified","reason":reason,"receipt_invalidated":true})) } } else { result }
}

fn native_source(version:&str,labels:&Value)->Result<String,String>{
    if labels.get("org.opencontainers.image.source").and_then(Value::as_str)!=Some("https://github.com/ggml-org/llama.cpp"){return Err("primary image does not declare the official native engine source".into());}
    let source=labels.get("org.opencontainers.image.revision").and_then(Value::as_str).filter(|s|s.len()==40&&s.bytes().all(|b|b.is_ascii_hexdigit()&&!b.is_ascii_uppercase())).ok_or("primary image lacks an exact native source revision")?;
    let pattern=regex::Regex::new(r"commit ([0-9a-f]{7,40})").map_err(|e|e.to_string())?;
    let revision=pattern.captures(version).and_then(|v|v.get(1)).map(|v|v.as_str()).ok_or("native primary version probe lacks source identity")?;
    if !source.starts_with(revision){return Err("actual native primary executable and its image source provenance disagree".into());}
    Ok(source.into())
}

fn capabilities(root:&Path,facts:Option<&Path>)->Result<Value,String>{
    let data=mios_resolver::resolve_merged(Some(root),false).map_err(|e|e.to_string())?;
    let policy:EnginePolicy=data.get("ai").and_then(|x|x.get("engine_policy")).ok_or("missing [ai.engine_policy]")?.clone().try_into().map_err(|e|format!("engine policy: {e}"))?;
    let facts=match facts{Some(path)=>load_json(path)?,None=>{
        let machine=fs::read_to_string(rooted(root,Path::new("/etc/machine-id"))).unwrap_or_else(|_|"unknown-machine".into()).trim().to_owned();
        let identity=fs::read_to_string(rooted(root,Path::new("/proc/cpuinfo"))).ok().and_then(|text|text.lines().find_map(|l|l.strip_prefix("model name").and_then(|l|l.split_once(':')).map(|(_,s)|s.trim().to_owned()))).unwrap_or_else(||"CPU (identity unavailable)".into());
        // The verified CPU producer establishes CPU capability only. It does not turn
        // unprobed NPU/TPU/PCI devices into working accelerators by naming them.
        let (native,_,_,_)=Policy::load(root)?;
        CapabilityFacts{captured_unix_s:now(),machine:machine.clone(),devices:vec![ComputeCapability{machine,physical_id:"cpu".into(),identity,kind:"cpu".into(),backend:"cpu".into(),native_probe:verify(root,&native).is_ok(),sglang_probe:false,compatibility_group:String::new()}]}
    }};
    engine_policy(&policy,&facts)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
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
    pub max_fact_age_s: u64,
    pub max_proof_age_s: u64,
    pub probe_timeout_s: u64,
    pub min_machines: usize,
}

fn absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|v| matches!(v, Component::ParentDir))
}
fn rooted(root: &Path, path: &Path) -> PathBuf { root.join(path.strip_prefix("/").unwrap_or(path)) }
fn hash_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop { let n = f.read(&mut buf).map_err(|e| e.to_string())?; if n == 0 { break; } h.update(&buf[..n]); }
    Ok(format!("{:x}", h.finalize()))
}
fn sha(s: &str) -> bool { s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) }
fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() }
fn fresh(when: u64, age: u64) -> Result<(), String> {
    if when > now().saturating_add(5) || now().saturating_sub(when) > age { Err("runtime evidence is stale or future-dated".into()) } else { Ok(()) }
}
fn load_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Result<T, String> {
    let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() || meta.len() > 1024 * 1024 { return Err("evidence must be a regular file no larger than 1 MiB".into()); }
    serde_json::from_reader(File::open(path).map_err(|e| e.to_string())?).map_err(|e| format!("{}: {e}", path.display()))
}

impl Policy {
    fn load(root: &Path) -> Result<(Self, u16, u16, PathBuf), String> {
        let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
        let value = data.get("llamacpp").and_then(|x| x.get("distributed")).ok_or("missing [llamacpp.distributed]")?;
        let p: Self = value.clone().try_into().map_err(|e| format!("{CONFIG}: {e}"))?;
        p.validate()?;
        let stack=data.get("ports").and_then(|x|x.get("stack_id")).and_then(toml::Value::as_integer).filter(|x|*x>=0).ok_or("ports.stack_id must be a nonnegative integer")?;
        let offset=stack.checked_mul(10000).ok_or("port stack offset overflow")?;
        let port = |key: &str| data.get("ports").and_then(|x| x.get(key)).and_then(toml::Value::as_integer).and_then(|x|x.checked_add(offset)).and_then(|x| u16::try_from(x).ok()).filter(|x| *x != 0).ok_or_else(|| format!("effective ports.{key} must be a TCP port"));
        let models = data.get("llamacpp").and_then(|x| x.get("models_dir")).and_then(toml::Value::as_str).ok_or("missing llamacpp.models_dir")?;
        if !absolute(Path::new(models)) { return Err("llamacpp.models_dir must be absolute".into()); }
        Ok((p, port("rpc_igpu")?, port("llm_distributed")?, models.into()))
    }
    fn validate(&self) -> Result<(), String> {
        if self.engine != "llamacpp-rpc" { return Err("unsupported native distributed engine; this producer serves llamacpp-rpc only".into()); }
        if self.source_url != "https://github.com/ggml-org/llama.cpp.git" || self.source_commit.len() != 40 || !self.source_commit.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) { return Err("native producer requires the official source and an exact lowercase 40-digit commit".into()); }
        if !self.image.starts_with("localhost/") || self.image.chars().any(char::is_whitespace) || self.build_base.is_empty() || self.build_base.chars().any(char::is_whitespace) { return Err("invalid native producer image reference".into()); }
        for path in [&self.artifact_dir, &self.facts_file, &self.proof_file, &self.route_file] { if !absolute(path) { return Err("native artifact/state paths must be absolute without parent traversal".into()); } }
        if self.worker_threads == 0 || self.worker_threads > 64 || self.worker_memory_mib < 512 || self.worker_memory_mib > 1_048_576 || self.host_reserve_mib < 2048 || self.host_reserve_mib > 1_048_576 || self.workspace_mib_per_device < 256 || self.workspace_mib_per_device > 1_048_576 || self.context < 64 || self.context > 131072 || self.parallel == 0 || self.parallel > 16 || self.batch == 0 || self.ubatch == 0 || self.ubatch > self.batch || self.max_fact_age_s == 0 || self.max_fact_age_s > 300 || self.max_proof_age_s == 0 || self.max_proof_age_s > 86400 || self.probe_timeout_s == 0 || self.probe_timeout_s > 30 || self.min_machines < 2 || self.min_machines > 16 || self.build_jobs == 0 || self.build_jobs > 8 { return Err("native inference budgets or deadlines are outside the admitted bounds".into()); }
        if self.model_name.is_empty() || !self.model_name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_:./".contains(&b)) { return Err("invalid distributed model name".into()); }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest { schema: u64, source_commit: String, backend: String, rpc: bool, target_arch:String, required_cpu_features:Vec<String>, files: std::collections::BTreeMap<String, String> }
fn verify(root: &Path, p: &Policy) -> Result<Value, String> {
    let dir = rooted(root, &p.artifact_dir);
    let manifest: Manifest = load_json(&dir.join("manifest.json"))?;
    if manifest.schema != 1 || manifest.source_commit != p.source_commit || manifest.backend != "cpu" || !manifest.rpc || manifest.files.len() != 2 || manifest.target_arch != std::env::consts::ARCH { return Err("unsupported or incompatible native engine artifact manifest/architecture".into()); }
    if !manifest.required_cpu_features.is_empty(){
        let cpuinfo=fs::read_to_string(rooted(root,Path::new("/proc/cpuinfo"))).map_err(|e|e.to_string())?;
        let flags=cpuinfo.lines().find_map(|l|l.strip_prefix("flags").and_then(|l|l.split_once(':')).map(|(_,v)|v.split_whitespace().collect::<BTreeSet<_>>())).ok_or("cannot verify native artifact CPU instruction requirements")?;
        if manifest.required_cpu_features.iter().any(|feature|!flags.contains(feature.as_str())){return Err("CPU does not support the native artifact's declared instruction requirements".into());}
    }
    for name in ["llama-server", "ggml-rpc-server"] {
        let expected = manifest.files.get(name).filter(|h| sha(h)).ok_or("missing executable SHA-256 in native manifest")?;
        let path = dir.join(name);
        if fs::symlink_metadata(&path).map_err(|e| e.to_string())?.file_type().is_symlink() || hash_file(&path)? != *expected { return Err(format!("native artifact hash mismatch: {name}")); }
    }
    Ok(json!({"state":"supported", "engine":p.engine, "source_commit":manifest.source_commit, "backend":"cpu", "rpc":true}))
}

/// Bounded native probes use files rather than pipes, so a verbose backend cannot deadlock on pipe capacity.
fn capture(cmd: &mut Command, timeout_s: u64) -> Result<String, String> {
    let out = tempfile::tempfile().map_err(|e| e.to_string())?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut read = out.try_clone().map_err(|e| e.to_string())?;
    let mut child = cmd.stdin(Stdio::null()).stdout(out).stderr(err).spawn().map_err(|e| e.to_string())?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? { break status; }
        if start.elapsed() > Duration::from_secs(timeout_s) { let _ = child.kill(); let _ = child.wait(); return Err(format!("native probe exceeded {timeout_s}s and was terminated")); }
        thread::sleep(Duration::from_millis(20));
    };
    read.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut text = String::new();
    read.take(1024 * 1024).read_to_string(&mut text).map_err(|e| e.to_string())?;
    if !status.success() { return Err(format!("native probe failed ({status}): {}", text.chars().take(2000).collect::<String>())); }
    Ok(text)
}
fn tailnet(ip: Ipv4Addr) -> bool { let b = ip.octets(); b[0] == 100 && (64..=127).contains(&b[1]) }
fn mesh(root: &Path, timeout: u64) -> Result<Value, String> {
    if root != Path::new("/") { return Err("network discovery runs only against the live root".into()); }
    serde_json::from_str(&capture(Command::new("tailscale").args(["status", "--json"]), timeout)?).map_err(|e| e.to_string())
}
fn mesh_ips(data: &Value, own: bool) -> Vec<Ipv4Addr> {
    let mut out = BTreeSet::new();
    let mut add = |v: &Value| {
        if !v.get("Online").and_then(Value::as_bool).unwrap_or(false) { return; }
        if let Some(ips) = v.get("TailscaleIPs").and_then(Value::as_array) {
            for ip in ips { if let Some(ip) = ip.as_str().and_then(|s| s.parse::<Ipv4Addr>().ok()).filter(|ip| tailnet(*ip)) { out.insert(ip); } }
        }
    };
    if let Some(v) = data.get("Self") { add(v); }
    if !own { if let Some(peers) = data.get("Peer").and_then(Value::as_object) { for peer in peers.values() { add(peer); } } }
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
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Facts { pub captured_unix_s: u64, pub model: PathBuf, pub devices: Vec<Device> }

fn discover(root: &Path, p: &Policy, port: u16) -> Result<Value, String> {
    let artifact = verify(root, p);
    let inventory = mesh(root, p.probe_timeout_s)?;
    let candidates: Vec<_> = mesh_ips(&inventory, false).into_iter().take(64).map(|ip| SocketAddr::new(IpAddr::V4(ip), port)).collect();
    let probes: Vec<_> = candidates.into_iter().map(|addr| thread::spawn(move || (addr, TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()))).collect();
    let reachable: Vec<_> = probes.into_iter().filter_map(|p| p.join().ok()).filter_map(|(addr, ready)| ready.then_some(addr.to_string())).collect();
    let devices = if artifact.is_ok() && !reachable.is_empty() {
        capture(Command::new(rooted(root, &p.artifact_dir).join("llama-server")).args(["--rpc", &reachable.join(","), "--list-devices"]), p.probe_timeout_s).map(Value::String).unwrap_or_else(|e| json!({"error":e}))
    } else { Value::Null };
    Ok(json!({"state":if artifact.is_ok(){"discovered_unverified"}else{"unsupported"}, "artifact":artifact.unwrap_or_else(|e|json!({"error":e})), "reachable_rpc_endpoints":reachable, "native_device_listing":devices, "reason":"Discovery does not attest remote artifact hashes or reserve their memory. A provisioner must supply fresh verified device facts before admission."}))
}

fn worker(root: &Path, p: &Policy, port: u16, exec: bool) -> Result<Value, String> {
    verify(root, p)?;
    let avail = crate::mem_admit::parse_available_mb(&fs::read_to_string(rooted(root, Path::new("/proc/meminfo"))).map_err(|e| e.to_string())?)?;
    if avail < p.host_reserve_mib.checked_add(p.worker_memory_mib).ok_or("worker budget overflow")? { return Err(format!("RPC worker admission refused: {avail} MiB available, needs {} MiB plus {} MiB host reserve", p.worker_memory_mib, p.host_reserve_mib)); }
    let bind = mesh(root, p.probe_timeout_s).ok().and_then(|v| mesh_ips(&v, true).first().copied()).unwrap_or(Ipv4Addr::LOCALHOST);
    let argv = vec!["--host".into(), bind.to_string(), "--port".into(), port.to_string(), "--device".into(), "CPU".into(), "--threads".into(), p.worker_threads.to_string(), "--cache".into()];
    if exec {
        if root != Path::new("/") { return Err("worker execution requires the live root".into()); }
        let mut nonce=[0u8;32];File::open("/dev/urandom").and_then(|mut f|f.read_exact(&mut nonce)).map_err(|e|e.to_string())?;
        let session=nonce.iter().map(|v|format!("{v:02x}")).collect::<String>();
        eprintln!("MIOS_RPC_SESSION nonce={} source_commit={} endpoint={}:{} pid={} started_unix_s={}",session,p.source_commit,bind,port,std::process::id(),now());
        let mut cmd = Command::new(p.artifact_dir.join("ggml-rpc-server"));
        cmd.args(&argv).env("GGML_RPC_NO_RDMA", "1");
        replace(cmd)?;
    }
    Ok(json!({"state":"admitted", "bind":bind, "backend":"cpu", "memory_budget_bytes":p.worker_memory_mib*MIB, "argv":argv}))
}

// Parse metadata only: no tensor bytes or executable model templates are evaluated.
fn num<R: Read>(r: &mut R, n: usize) -> Result<u64, String> { let mut b=[0u8;8]; r.read_exact(&mut b[..n]).map_err(|e|e.to_string())?; Ok(u64::from_le_bytes(b)) }
fn string<R: Read + Seek>(r: &mut R, retain: bool) -> Result<String,String> {
    let n=num(r,8)?;
    if n>64*1024*1024 {return Err("GGUF string exceeds metadata bound".into());}
    if !retain {r.seek(SeekFrom::Current(i64::try_from(n).map_err(|e|e.to_string())?)).map_err(|e|e.to_string())?;return Ok(String::new());}
    if n>4096{return Err("GGUF key exceeds bound".into());}
    let mut b=vec![0;n as usize];r.read_exact(&mut b).map_err(|e|e.to_string())?;String::from_utf8(b).map_err(|e|e.to_string())
}
fn skip<R: Read + Seek>(r:&mut R, typ:u64)->Result<Option<u64>,String>{
    match typ {
        0|1|7=>num(r,1).map(Some),2|3=>num(r,2).map(Some),4|5|6=>num(r,4).map(Some),10..=12=>num(r,8).map(Some),
        8=>{string(r,false)?;Ok(None)},
        9=>{let t=num(r,4)?;let n=num(r,8)?;if n>10_000_000||t==9{return Err("unsupported GGUF metadata array".into());}for _ in 0..n{skip(r,t)?;}Ok(None)},
        _=>Err("unknown GGUF metadata type".into())
    }
}
fn geometry(path:&Path)->Result<(u64,u64,u64),String>{
    let mut r=BufReader::new(File::open(path).map_err(|e|e.to_string())?);
    if num(&mut r,4)?!=0x46554747||!matches!(num(&mut r,4)?,2|3){return Err("model must be GGUF v2/v3".into());}
    let _tensors=num(&mut r,8)?;let count=num(&mut r,8)?;if count>100_000{return Err("GGUF metadata count exceeds bound".into());}
    let mut vals=std::collections::BTreeMap::new();let mut arch=String::new();
    for _ in 0..count {let key=string(&mut r,true)?;let typ=num(&mut r,4)?;if key=="general.architecture"&&typ==8{arch=string(&mut r,true)?;}else if let Some(value)=skip(&mut r,typ)?{vals.insert(key,value);}}
    if !["llama","qwen2","qwen3","gemma","gemma2","gemma3","granite","lfm2"].contains(&arch.as_str()){return Err(format!("unsupported GGUF KV geometry: {arch}"));}
    let get=|k:&str|vals.get(&format!("{arch}.{k}")).copied().filter(|x|*x>0).ok_or_else(||format!("missing GGUF {arch}.{k}"));
    let layers=get("block_count")?;let hidden=get("embedding_length")?;let context=get("context_length")?;
    if layers>256||hidden>32768||context>16_777_216{return Err("GGUF geometry exceeds admitted bounds".into());}
    Ok((layers,hidden,context))
}

#[derive(Debug, Serialize)]
pub struct Plan { source_commit:String, model_sha256:String, model:String, model_name:String, context:u64, parallel:u64, devices:Vec<Device>, split:Vec<u64>, required_bytes:u64, argv:Vec<String>, plan_sha256:String }
fn checked_plan(root:&Path,p:&Policy,rpc_port:u16,http_port:u16,models:&Path,facts:&Facts)->Result<Plan,String>{
    let result=plan(root,p,rpc_port,http_port,models,facts)?;
    let help=capture(Command::new(rooted(root,&p.artifact_dir).join("llama-server")).arg("--help"),p.probe_timeout_s)?;
    let supported:BTreeSet<_>=help.split_whitespace().map(|v|v.trim_end_matches(',')).collect();
    for arg in result.argv.iter().filter(|arg|arg.starts_with("--")){
        if !supported.contains(arg.as_str()){return Err(format!("the actual native engine does not advertise required option {arg}"));}
    }
    Ok(result)
}
fn plan(root:&Path,p:&Policy,rpc_port:u16,http_port:u16,models:&Path,facts:&Facts)->Result<Plan,String>{
    verify(root,p)?;fresh(facts.captured_unix_s,p.max_fact_age_s)?;
    if !absolute(&facts.model)||!facts.model.starts_with(models){return Err("model must be under the SSOT models directory".into());}
    let model=rooted(root,&facts.model);let real=fs::canonicalize(&model).map_err(|e|e.to_string())?;
    let real_models=fs::canonicalize(rooted(root,models)).map_err(|e|e.to_string())?;
    if !real.starts_with(&real_models){return Err("model symlink escapes the SSOT models directory".into());}
    let size=fs::metadata(&real).map_err(|e|e.to_string())?.len();
    let (layers,hidden,max_context)=geometry(&real)?;if p.context>max_context{return Err("requested context exceeds GGUF context_length".into());}
    // Dense f16 K+V for every block and every embedding dimension is a conservative bound
    // for the explicitly supported standard GQA/MHA and hybrid LFM architectures, even with q8 caches.
    let kv=layers.checked_mul(hidden).and_then(|x|x.checked_mul(p.context)).and_then(|x|x.checked_mul(p.parallel)).and_then(|x|x.checked_mul(4)).ok_or("KV budget overflow")?;
    if facts.devices.len()<p.min_machines||facts.devices.len()>16{return Err("native distribution requires 2..16 admitted devices".into());}
    let mut machines=BTreeSet::new();let mut endpoints=BTreeSet::new();let mut names=BTreeSet::new();let mut split=Vec::new();
    for (index,d) in facts.devices.iter().enumerate(){
        let mesh_addr=matches!(d.endpoint.ip(),IpAddr::V4(ip) if tailnet(ip));
        if !mesh_addr||d.endpoint.port()!=rpc_port||d.source_commit!=p.source_commit||d.backend!="cpu"||d.machine.is_empty()||!sha(&d.session_id)||!names.insert(d.device.clone())||!endpoints.insert(d.endpoint)||d.device!=format!("RPC{index}"){return Err("device facts must name distinct ordered CPU RPC devices, session nonces, verified source commits and trusted mesh endpoints".into());}
        fresh(d.session_started_unix_s,p.max_proof_age_s)?;
        machines.insert(d.machine.clone());
        if d.admitted_bytes>p.worker_memory_mib*MIB||d.admitted_bytes>d.available_bytes{return Err("device reservation exceeds admitted worker or currently available memory".into());}
        let available=d.admitted_bytes.checked_sub(p.workspace_mib_per_device*MIB).filter(|x|*x>=MIB).ok_or("device has no capacity after workspace reservation")?;
        split.push(available/MIB);
    }
    if machines.len()<p.min_machines{return Err("a distributed route requires distinct physical machine identities".into());}
    let required=size.checked_add(kv).ok_or("model memory budget overflow")?;
    let capacity=split.iter().try_fold(0u64,|s,x|s.checked_add(*x*MIB)).ok_or("capacity overflow")?;
    if required>capacity{return Err(format!("native inference admission refused: weights+KV need {required} bytes, devices provide {capacity} after workspace reserves"));}
    // Whole layers cannot be divided arbitrarily: reserve one maximum-sized layer on EVERY device.
    let rounding=required.div_ceil(layers);
    for (d,share) in facts.devices.iter().zip(&split){
        let planned=required.checked_mul(*share).ok_or("split overflow")?.div_ceil(split.iter().sum());
        if planned.checked_add(rounding).and_then(|x|x.checked_add(p.workspace_mib_per_device*MIB)).filter(|x|*x<=d.admitted_bytes).is_none(){return Err("layer rounding exceeds a device reservation; increase headroom or use a smaller model/context".into());}
    }
    let endpoints=facts.devices.iter().map(|d|d.endpoint.to_string()).collect::<Vec<_>>().join(",");
    let devices=facts.devices.iter().map(|d|d.device.as_str()).collect::<Vec<_>>().join(",");
    let proportions=split.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
    let argv=vec!["--model".into(),facts.model.display().to_string(),"--alias".into(),p.model_name.clone(),"--host".into(),"127.0.0.1".into(),"--port".into(),http_port.to_string(),"--rpc".into(),endpoints,"--device".into(),devices,"--split-mode".into(),"layer".into(),"--tensor-split".into(),proportions,"--n-gpu-layers".into(),"all".into(),"--ctx-size".into(),(p.context*p.parallel).to_string(),"--parallel".into(),p.parallel.to_string(),"--threads".into(),p.worker_threads.to_string(),"--batch-size".into(),p.batch.to_string(),"--ubatch-size".into(),p.ubatch.to_string(),"--cache-type-k".into(),"q8_0".into(),"--cache-type-v".into(),"q8_0".into(),"--flash-attn".into(),"on".into(),"--fit".into(),"off".into()];
    let mut out=Plan{source_commit:p.source_commit.clone(),model_sha256:hash_file(&real)?,model:facts.model.display().to_string(),model_name:p.model_name.clone(),context:p.context,parallel:p.parallel,devices:facts.devices.clone(),split,required_bytes:required,argv,plan_sha256:String::new()};
    out.plan_sha256=format!("{:x}",Sha256::digest(serde_json::to_vec(&out).map_err(|e|e.to_string())?));Ok(out)
}

#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof { captured_unix_s:u64, plan_sha256:String, source_commit:String, completion:LogRef, cancel_before:LogRef, cancel_after:LogRef, cancel_transport:LogRef, missing_peer:LogRef, peers:Vec<PeerProof> }
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerProof { endpoint:SocketAddr, log:PathBuf, log_sha256:String }
#[derive(Debug,Deserialize)]
#[serde(deny_unknown_fields)]
struct LogRef { path:PathBuf, sha256:String }
fn witness(root:&Path,reference:&LogRef)->Result<String,String>{
    if !absolute(&reference.path)||!sha(&reference.sha256){return Err("invalid proof witness path/hash".into());}
    let path=rooted(root,&reference.path);let meta=fs::metadata(&path).map_err(|e|e.to_string())?;
    if !meta.is_file()||meta.len()>64*1024*1024||hash_file(&path)?!=reference.sha256{return Err("proof witness is oversized or its hash changed".into());}
    fs::read_to_string(path).map_err(|e|e.to_string())
}
fn proof(root:&Path,p:&Policy,plan:&Plan,path:&Path)->Result<(),String>{
    let receipt:Proof=load_json(path)?;fresh(receipt.captured_unix_s,p.max_proof_age_s)?;
    if receipt.plan_sha256!=plan.plan_sha256||receipt.source_commit!=p.source_commit||receipt.peers.len()!=plan.devices.len(){return Err("runtime proof does not match this plan or its admitted peers".into());}
    let completed:Value=serde_json::from_str(&witness(root,&receipt.completion)?).map_err(|e|e.to_string())?;
    if completed.pointer("/usage/completion_tokens").and_then(Value::as_u64).unwrap_or(0)==0||completed.pointer("/choices/0/message/content").and_then(Value::as_str).is_none_or(|s|s.trim().is_empty()){return Err("completion witness has no actual generated tokens/answer".into());}
    let before:Value=serde_json::from_str(&witness(root,&receipt.cancel_before)?).map_err(|e|e.to_string())?;
    let after:Value=serde_json::from_str(&witness(root,&receipt.cancel_after)?).map_err(|e|e.to_string())?;
    let before=before.as_array().ok_or("cancellation witness must be a native /slots array")?;
    let after=after.as_array().ok_or("cancellation witness must be a native /slots array")?;
    if !before.iter().any(|slot|slot.get("is_processing")==Some(&Value::Bool(true))&&slot.get("id").is_some()&&after.iter().any(|a|a.get("id")==slot.get("id")&&a.get("is_processing")==Some(&Value::Bool(false)))){return Err("native slot witnesses do not show busy-to-idle after cancellation".into());}
    let transport=witness(root,&receipt.cancel_transport)?;
    if !transport.contains("data:")||!transport.contains("curl: (28)"){return Err("cancellation witness must preserve an interrupted live SSE transport".into());}
    let missing=witness(root,&receipt.missing_peer)?;
    if !missing.to_lowercase().contains("failed to connect"){return Err("missing-peer witness does not contain a native connection failure".into());}
    let mut seen=BTreeSet::new();
    for peer in receipt.peers{
        if !seen.insert(peer.endpoint)||!plan.devices.iter().any(|d|d.endpoint==peer.endpoint)||!absolute(&peer.log)||!sha(&peer.log_sha256)||hash_file(&rooted(root,&peer.log))?!=peer.log_sha256{return Err("runtime proof requires unique peers and matching preserved log hashes".into());}
        let log_path=rooted(root,&peer.log);
        if fs::metadata(&log_path).map_err(|e|e.to_string())?.len()>64*1024*1024{return Err("preserved RPC proof log exceeds 64 MiB".into());}
        let log=fs::read_to_string(log_path).map_err(|e|e.to_string())?;
        let device=plan.devices.iter().find(|d|d.endpoint==peer.endpoint).ok_or("proof peer is not admitted")?;
        let header=format!("MIOS_RPC_SESSION nonce={} source_commit={} endpoint={} ",device.session_id,p.source_commit,peer.endpoint);
        let log=log.rsplit_once(&header).map(|(_,records)|records).ok_or("RPC log session/source/endpoint does not match fresh device facts")?;
        let allocation=regex::Regex::new(r"\[alloc_buffer\].*remote_ptr: 0x[1-9a-fA-F][0-9a-fA-F]*, remote_size: ").map_err(|e|e.to_string())?;
        let graphs=log.lines().filter(|l|l.contains("[graph_compute]")&&l.contains("n_nodes:")).count() as u64;
        if !allocation.is_match(log)||graphs==0{return Err("preserved worker log has no native positive allocation and graph computation".into());}
    }
    Ok(())
}
fn write_json(path:&Path,value:&Value)->Result<(),String>{
    let parent=path.parent().ok_or("output has no parent")?;
    // /var state directories belong to tmpfiles/StateDirectory, never ad-hoc mkdir.
    if !parent.is_dir(){return Err(format!("{} must already exist (declared StateDirectory)",parent.display()));}
    let mut f=tempfile::NamedTempFile::new_in(parent).map_err(|e|e.to_string())?;
    serde_json::to_writer_pretty(f.as_file_mut(),value).map_err(|e|e.to_string())?;
    f.as_file().sync_all().map_err(|e|e.to_string())?;
    f.persist(path).map_err(|e|e.to_string())?;Ok(())
}
fn replace(mut command:Command)->Result<(),String>{
    #[cfg(unix)] {use std::os::unix::process::CommandExt;Err(command.exec().to_string())}
    #[cfg(not(unix))] {let _=&mut command;Err("native distributed execution is supported on Linux only".into())}
}

pub fn run(action:Action)->Result<Value,String>{
    let root=match &action {Action::PrimaryProof{root,..}|Action::PrimaryAdmission{root}|Action::Capabilities{root,..}|Action::Discover{root}|Action::BuildInputs{root}|Action::VerifyArtifact{root}|Action::Worker{root,..}|Action::Plan{root,..}|Action::Apply{root,..}|Action::Serve{root}=>root.clone().unwrap_or_else(||"/".into())};
    let (p,rpc_port,http_port,models)=Policy::load(&root)?;
    match action{
        Action::PrimaryProof{apply,..}=>primary_proof(&root,apply),
        Action::PrimaryAdmission{..}=>{let data=mios_resolver::resolve_merged(Some(&root),false).map_err(|e|e.to_string())?;Ok(json!({"state":"admitted","primary_engine":primary_engine(&data)?}))},
        Action::Capabilities{facts,..}=>capabilities(&root,facts.as_deref()),
        Action::BuildInputs{..}=>Ok(json!({"source_url":p.source_url,"source_commit":p.source_commit,"build_base":p.build_base,"image":p.image,"build_jobs":p.build_jobs,"artifact_dir":p.artifact_dir})),
        Action::VerifyArtifact{..}=>verify(&root,&p),
        Action::Discover{..}=>discover(&root,&p,rpc_port),
        Action::Worker{exec,..}=>worker(&root,&p,rpc_port,exec),
        Action::Plan{facts,..}=>serde_json::to_value(checked_plan(&root,&p,rpc_port,http_port,&models,&load_json(&facts)?)?).map_err(|e|e.to_string()),
        Action::Apply{facts,proof:receipt,..}=>{let result=checked_plan(&root,&p,rpc_port,http_port,&models,&load_json(&facts)?)?;proof(&root,&p,&result,&receipt)?;let value=serde_json::to_value(result).map_err(|e|e.to_string())?;write_json(&rooted(&root,&p.route_file),&value)?;Ok(value)},
        Action::Serve{..}=>{
            if root!=Path::new("/"){return Err("native distributed serving requires the live root".into());}
            let facts:Facts=load_json(&p.facts_file)?;let result=checked_plan(&root,&p,rpc_port,http_port,&models,&facts)?;proof(&root,&p,&result,&p.proof_file)?;
            // Re-probe the actual device order immediately before starting; a dead peer or changed
            // enumeration must refuse rather than falling back to one local model silently.
            let listing=capture(Command::new(p.artifact_dir.join("llama-server")).args(["--rpc",&facts.devices.iter().map(|d|d.endpoint.to_string()).collect::<Vec<_>>().join(","),"--list-devices"]),p.probe_timeout_s)?;
            for device in &facts.devices{if !listing.lines().any(|line|line.trim_start().starts_with(&format!("{}: {} ",device.device,device.endpoint))){return Err("native device enumeration changed or a peer is unavailable".into());}}
            let mut command=Command::new(p.artifact_dir.join("llama-server"));command.args(&result.argv).env("GGML_RPC_NO_RDMA","1");replace(command)?;Ok(Value::Null)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn policy() -> Policy {
        let data: toml::Value = include_str!("../../../../usr/share/mios/mios.toml").parse().unwrap();
        data["llamacpp"]["distributed"].clone().try_into().unwrap()
    }
    fn fixture() -> (tempfile::TempDir, Policy, Facts) {
        let root=tempfile::tempdir().unwrap();let p=policy();
        let dir=rooted(root.path(),&p.artifact_dir);fs::create_dir_all(&dir).unwrap();
        for name in ["llama-server","ggml-rpc-server"] {fs::write(dir.join(name),name).unwrap();}
        let files:std::collections::BTreeMap<_,_>=["llama-server","ggml-rpc-server"].into_iter().map(|name|(name,hash_file(&dir.join(name)).unwrap())).collect();
        fs::write(dir.join("manifest.json"),serde_json::to_vec(&json!({"schema":1,"source_commit":p.source_commit,"backend":"cpu","rpc":true,"target_arch":std::env::consts::ARCH,"required_cpu_features":[],"files":files})).unwrap()).unwrap();
        let model=PathBuf::from("/usr/share/mios/llamacpp/models/test.gguf");let path=rooted(root.path(),&model);fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f=File::create(path).unwrap();
        for value in [0x46554747u32,3] {f.write_all(&value.to_le_bytes()).unwrap();}
        f.write_all(&0u64.to_le_bytes()).unwrap();f.write_all(&4u64.to_le_bytes()).unwrap();
        fn s(f:&mut File,s:&str){f.write_all(&(s.len() as u64).to_le_bytes()).unwrap();f.write_all(s.as_bytes()).unwrap();}
        s(&mut f,"general.architecture");f.write_all(&8u32.to_le_bytes()).unwrap();s(&mut f,"llama");
        for (key,value) in [("llama.block_count",8u32),("llama.embedding_length",256),("llama.context_length",32768)]{s(&mut f,key);f.write_all(&4u32.to_le_bytes()).unwrap();f.write_all(&value.to_le_bytes()).unwrap();}
        f.set_len(MIB).unwrap();
        let devices=(0..2).map(|n|Device{machine:format!("machine-{n}"),endpoint:format!("100.64.0.{}:8550",n+1).parse().unwrap(),device:format!("RPC{n}"),source_commit:p.source_commit.clone(),available_bytes:p.worker_memory_mib*MIB,admitted_bytes:p.worker_memory_mib*MIB,backend:"cpu".into(),session_id:format!("{n:064x}"),session_started_unix_s:now()}).collect();
        (root,p,Facts{captured_unix_s:now(),model,devices})
    }
    fn make_plan(root:&Path,p:&Policy,facts:&Facts)->Result<Plan,String>{plan(root,p,8550,8530,Path::new("/usr/share/mios/llamacpp/models"),facts)}
    #[test]
    fn matched_pair_and_ordered_native_split(){let(r,p,f)=fixture();let x=make_plan(r.path(),&p,&f).unwrap();assert_eq!(x.devices[0].device,"RPC0");assert!(x.argv.windows(2).any(|a|a==["--device","RPC0,RPC1"]));assert!(x.argv.windows(2).any(|a|a==["--rpc","100.64.0.1:8550,100.64.0.2:8550"]));assert!(x.argv.windows(2).any(|a|a==["--split-mode","layer"]));assert!(x.required_bytes>MIB);}
    #[test]
    fn refuses_forged_artifact(){let(r,p,f)=fixture();fs::write(rooted(r.path(),&p.artifact_dir).join("llama-server"),"changed").unwrap();assert!(make_plan(r.path(),&p,&f).unwrap_err().contains("hash mismatch"));}
    #[test]
    fn refuses_wrong_source_order_and_public_endpoint(){let(r,p,mut f)=fixture();f.devices[1].source_commit="0".repeat(40);assert!(make_plan(r.path(),&p,&f).is_err());f.devices[1].source_commit=p.source_commit.clone();f.devices[1].device="RPC9".into();assert!(make_plan(r.path(),&p,&f).is_err());f.devices[1].device="RPC1".into();f.devices[1].endpoint="0.0.0.0:8550".parse().unwrap();assert!(make_plan(r.path(),&p,&f).is_err());}
    #[test]
    fn refuses_single_machine_and_stale_facts(){let(r,p,mut f)=fixture();f.devices[1].machine=f.devices[0].machine.clone();assert!(make_plan(r.path(),&p,&f).unwrap_err().contains("distinct physical"));f.devices[1].machine="other".into();f.captured_unix_s=0;assert!(make_plan(r.path(),&p,&f).unwrap_err().contains("stale"));}
    #[test]
    fn refuses_overcommit_and_context_overflow(){let(r,mut p,mut f)=fixture();f.devices[1].available_bytes=512*MIB;assert!(make_plan(r.path(),&p,&f).unwrap_err().contains("available memory"));f.devices[1].available_bytes=4096*MIB;p.context=65536;assert!(make_plan(r.path(),&p,&f).unwrap_err().contains("context_length"));}
    fn receipt(root:&Path,p:&Policy,plan:&Plan)->PathBuf{
        let dir=root.join("proof");fs::create_dir_all(&dir).unwrap();
        let put=|name:&str,text:&str|{let path=dir.join(name);fs::write(&path,text).unwrap();json!({"path":format!("/proof/{name}"),"sha256":hash_file(&path).unwrap()})};
        let peers:Vec<_>=plan.devices.iter().enumerate().map(|(n,d)|{let name=format!("worker-{n}.log");let text=format!("MIOS_RPC_SESSION nonce={} source_commit={} endpoint={} pid=1 started_unix_s={}\n[alloc_buffer] device: 0, size: 1 MiB -> remote_ptr: 0x1234, remote_size: 1 MiB\n[graph_compute] device: 0, uid: 1, n_nodes: 3, n_tensors: 5\n",d.session_id,p.source_commit,d.endpoint,now());let log=put(&name,&text);json!({"endpoint":d.endpoint,"log":log["path"],"log_sha256":log["sha256"]})}).collect();
        let value=json!({"captured_unix_s":now(),"plan_sha256":plan.plan_sha256,"source_commit":p.source_commit,"completion":put("completion.json",r#"{"usage":{"completion_tokens":2},"choices":[{"message":{"content":"Hello"}}]}"#),"cancel_before":put("before.json",r#"[{"id":0,"is_processing":true}]"#),"cancel_after":put("after.json",r#"[{"id":0,"is_processing":false}]"#),"cancel_transport":put("cancel.log","data: {stream}\ncurl: (28) Operation timed out\n"),"missing_peer":put("missing.log","connect_to_endpoint: failed to connect to unavailable peer\n"),"peers":peers});let path=dir.join("receipt.json");fs::write(&path,serde_json::to_vec(&value).unwrap()).unwrap();path
    }
    #[test]
    fn evidence_derives_native_counters_and_rejects_forged_flags(){let(r,p,f)=fixture();let plan=make_plan(r.path(),&p,&f).unwrap();let path=receipt(r.path(),&p,&plan);proof(r.path(),&p,&plan,&path).unwrap();let mut value:Value=load_json(&path).unwrap();value["cancel_released"]=json!(true);fs::write(&path,serde_json::to_vec(&value).unwrap()).unwrap();assert!(proof(r.path(),&p,&plan,&path).unwrap_err().contains("unknown field"));}
    #[test]
    fn refuses_changed_log_and_zero_allocation(){let(r,p,f)=fixture();let plan=make_plan(r.path(),&p,&f).unwrap();let path=receipt(r.path(),&p,&plan);let log=r.path().join("proof/worker-0.log");let content=fs::read_to_string(&log).unwrap().replace("0x1234","0x0");fs::write(&log,content).unwrap();assert!(proof(r.path(),&p,&plan,&path).is_err());let mut value:Value=load_json(&path).unwrap();value["peers"][0]["log_sha256"]=json!(hash_file(&log).unwrap());fs::write(&path,serde_json::to_vec(&value).unwrap()).unwrap();assert!(proof(r.path(),&p,&plan,&path).unwrap_err().contains("positive allocation"));}
    #[test]
    fn refuses_replayed_session(){let(r,p,f)=fixture();let mut plan=make_plan(r.path(),&p,&f).unwrap();let path=receipt(r.path(),&p,&plan);plan.devices[0].session_id="a".repeat(64);assert!(proof(r.path(),&p,&plan,&path).unwrap_err().contains("session/source/endpoint"));}
    #[test]
    fn online_mesh_discovery_is_exact_and_excludes_public_addresses(){let data=json!({"Self":{"Online":true,"TailscaleIPs":["100.64.0.2"]},"Peer":{"a":{"Online":true,"TailscaleIPs":["100.64.0.1","192.168.1.1"]},"b":{"Online":false,"TailscaleIPs":["100.64.0.3"]}}});assert_eq!(mesh_ips(&data,false),vec!["100.64.0.1".parse::<Ipv4Addr>().unwrap(),"100.64.0.2".parse().unwrap()]);assert_eq!(mesh_ips(&data,true).len(),1);}
}

#[cfg(test)]
mod engine_policy_tests {
    use super::*;
    fn policy()->EnginePolicy{EnginePolicy{primary:"llamacpp".into(),supplementary:"sglang".into(),supplementary_min_local_gpus:2,primary_receipt_file:"/run/mios/inference/primary-heavy.json".into(),primary_receipt_max_age_s:120,primary_probe_interval_s:30}}
    fn gpu(id:&str,machine:&str,backend:&str)->ComputeCapability{ComputeCapability{machine:machine.into(),physical_id:id.into(),identity:format!("physical-{id}"),kind:"gpu".into(),backend:backend.into(),native_probe:true,sglang_probe:true,compatibility_group:"independently-proven-group".into()}}
    fn select(devices:Vec<ComputeCapability>)->Value{engine_policy(&policy(),&CapabilityFacts{captured_unix_s:now(),machine:"this-blade".into(),devices}).unwrap()}
    #[test]
    fn one_local_gpu_and_remote_gpu_never_admit_sglang(){let result=select(vec![gpu("a","this-blade","cuda"),gpu("b","another-blade","cuda")]);assert_eq!(result["primary_engine"],"llamacpp");assert!(result["supplementary_engine"].is_null());}
    #[test]
    fn mixed_vendors_and_duplicate_physical_ids_do_not_qualify(){assert!(select(vec![gpu("a","this-blade","cuda"),gpu("b","this-blade","hip")])["supplementary_engine"].is_null());assert!(select(vec![gpu("a","this-blade","cuda"),gpu("a","this-blade","cuda")])["supplementary_engine"].is_null());}
    #[test]
    fn two_proven_compatible_local_gpus_only_add_a_supplement(){let result=select(vec![gpu("a","this-blade","cuda"),gpu("b","this-blade","cuda")]);assert_eq!(result["primary_engine"],"llamacpp");assert_eq!(result["supplementary_engine"],"sglang");}
    #[test]
    fn unsupported_tpu_keeps_identity_and_cpu_fallback(){let mut d=gpu("tpu","this-blade","cpu");d.kind="tpu".into();d.identity="Physical TPU device".into();let result=select(vec![d]);assert_eq!(result["fallback_backend"],"cpu");assert_eq!(result["devices"][0]["device"]["identity"],"Physical TPU device");assert_eq!(result["devices"][0]["llamacpp_supported"],false);}
    #[test]
    fn unproven_npu_or_sglang_is_not_activated(){let mut npu=gpu("npu","this-blade","openvino");npu.kind="npu".into();npu.native_probe=false;assert_eq!(select(vec![npu])["devices"][0]["llamacpp_supported"],false);let mut b=gpu("b","this-blade","cuda");b.sglang_probe=false;assert!(select(vec![gpu("a","this-blade","cuda"),b])["supplementary_engine"].is_null());}
}

#[cfg(test)]
mod primary_policy_tests {
    use super::*;
    #[test]
    fn primary_selector_refuses_legacy_profiles_without_deleting_them(){
        for engine in ["vllm","sglang"] {let data:toml::Value=format!("[ai]\nheavy_engine=\"{engine}\"\n").parse().unwrap();let before=data.clone();assert!(primary_engine(&data).unwrap_err().contains("migrate"));assert_eq!(data,before);}
        for engine in ["auto","llamacpp","llamacpp-vulkan"] {let data:toml::Value=format!("[ai]\nheavy_engine=\"{engine}\"\n").parse().unwrap();assert_eq!(primary_engine(&data).unwrap(),engine);}
    }
}

#[cfg(test)]
mod primary_provenance_tests {
    use super::*;
    #[test]
    fn actual_native_source_matches_image_not_the_unrelated_rpc_pair() {
        let labels=json!({"org.opencontainers.image.source":"https://github.com/ggml-org/llama.cpp","org.opencontainers.image.revision":"785322d17f2d51e5185cf996a1f4e46d87640841"});
        assert_eq!(native_source("version: 0.8.0-dev (build 12033, commit 785322d17)",&labels).unwrap(),"785322d17f2d51e5185cf996a1f4e46d87640841");
        assert!(native_source("version: build 12888, commit 713fee7fb",&labels).is_err());
        assert!(native_source("generic OpenAI model server",&labels).is_err());
        assert!(native_source("commit 785322d17",&json!({})).is_err());
    }
}
