// AI-hint: Root SSHSIG leases for one admitted native llama.cpp pool, carried only as non-secret cluster health metadata.
// AI-related: distributed_inference.rs, mios_native_sharing.py, mios.toml [llamacpp.sharing]
use super::*;
use std::io::Write;
const NAMESPACE: &str = "mios-native-inference-v1";
const PRIMARY_NAMESPACE: &str = "mios-primary-inference-v1";
const MAX_ENVELOPE: usize = 65536;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SharingPolicy {
    enabled: bool,
    producer: bool,
    route_primary: bool,
    #[serde(skip)]
    frontdoor_port: u16,
    receipt_file: PathBuf,
    binding_file: PathBuf,
    certification_file: PathBuf,
    qualification_file: PathBuf,
    signing_key: PathBuf,
    max_age_s: u64,
    probe_interval_s: u64,
    ssh_known_hosts: PathBuf,
    #[serde(rename = "health_url")]
    _health_url: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Process {
    pub machine_id: String,
    pub boot_id: String,
    pub process_id: u32,
    pub start_ticks: u64,
    pub executable_sha256: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Worker {
    process: Process,
    endpoint: SocketAddr,
    session_id: String,
    source_commit: String,
    // Trusted SSH provisioning records an explicit account and host. No shell expression.
    ssh_target: String,
    ssh_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contract: Option<backends::Contract>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_session: Option<backends::RuntimeSession>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Binding {
    schema: u64,
    coordinator: Process,
    tailnet_ip: IpAddr,
    endpoint: String,
    frontdoor_port: u16,
    model: String,
    source_commit: String,
    model_sha256: String,
    plan_sha256: String,
    plan_config_sha256: String,
    primary_qualification_sha256: Option<String>,
    frontdoor_config: PathBuf,
    frontdoor_config_sha256: String,
    workers: Vec<Worker>,
    // Public key only, pinned over the already trusted SSH provisioning channel.
    public_key: String,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lease {
    schema: u64,
    namespace: String,
    captured_unix_s: u64,
    expires_unix_s: u64,
    nonce: String,
    binding: Binding,
    probe_response_sha256: String,
    probe_tokens: u64,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    // Keep the signed bytes exact. Parsing/reformatting JSON before verifying is forbidden.
    payload: String,
    signature: String,
}
fn policy(root: &Path) -> Result<SharingPolicy, String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let mut p: SharingPolicy = data
        .get("llamacpp")
        .and_then(|v| v.get("sharing"))
        .ok_or("missing [llamacpp.sharing]")?
        .clone()
        .try_into()
        .map_err(|e| format!("{e}"))?;
    let ports = data.get("ports").ok_or("missing native sharing ports")?;
    let offset = ports
        .get("stack_id")
        .and_then(toml::Value::as_integer)
        .filter(|v| *v >= 0)
        .and_then(|v| v.checked_mul(10000))
        .ok_or("invalid native sharing stack offset")?;
    p.frontdoor_port = ports
        .get("llm_light")
        .and_then(toml::Value::as_integer)
        .and_then(|v| v.checked_add(offset))
        .and_then(|v| u16::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or("invalid native shared frontdoor port")?;
    if !p.enabled && !p.producer {
        return Err("native shared-pool consumption and production are disabled".into());
    }
    if p.max_age_s == 0
        || p.max_age_s > 120
        || p.probe_interval_s == 0
        || p.probe_interval_s > 30
        || p.probe_interval_s >= p.max_age_s
        || [
            &p.receipt_file,
            &p.binding_file,
            &p.certification_file,
            &p.qualification_file,
            &p.signing_key,
            &p.ssh_known_hosts,
        ]
        .iter()
        .any(|v| !absolute(v))
    {
        return Err(
            "native sharing requires protected absolute paths, <=120s leases and <=30s probes"
                .into(),
        );
    }
    Ok(p)
}
pub(super) fn is_producer(root: &Path) -> Result<bool, String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let sharing = data.get("llamacpp").and_then(|v| v.get("sharing"));
    Ok(sharing
        .and_then(|v| v.get("producer"))
        .and_then(toml::Value::as_bool)
        == Some(true))
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CohortCertification {
    schema: u64,
    source_commit: String,
    server_sha256: String,
    worker_sha256: String,
    model_sha256: String,
    historical_plan: Plan,
    runtime_proof: PathBuf,
    primary_qualification_sha256: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct QualifiedRequest {
    started_unix_ms: u64,
    finished_unix_ms: u64,
    response: LogRef,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConcurrentSlots {
    captured_unix_ms: u64,
    response: LogRef,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelQualification {
    schema: u64,
    source_commit: String,
    server_sha256: String,
    worker_sha256: String,
    model_sha256: String,
    plan_config_sha256: String,
    context_tokens: u64,
    nonce: String,
    tool_completion: LogRef,
    context_log: LogRef,
    concurrent_requests: Vec<QualifiedRequest>,
    #[serde(default)]
    concurrent_slots: Option<ConcurrentSlots>,
    #[serde(default)]
    context_request: Option<QualifiedRequest>,
}
fn qualified_primary(
    root: &Path,
    path: &Path,
    native: &Policy,
    plan: &Plan,
    digest: &str,
) -> Result<(), String> {
    let value: ModelQualification =
        serde_json::from_slice(&evidence(&rooted(root, path), Some(digest))?)
            .map_err(|e| e.to_string())?;
    if value.schema
        != (if plan.devices.iter().any(|d| d.contract.is_some()) {
            2
        } else {
            1
        })
        || value.source_commit != native.source_commit
        || value.model_sha256 != plan.model_sha256
        || value.server_sha256
            != hash_file(&rooted(root, &native.artifact_dir).join("llama-server"))?
        || value.worker_sha256
            != hash_file(&rooted(root, &native.artifact_dir).join("ggml-rpc-server"))?
        || value.plan_config_sha256 != plan_configuration(plan)?
        || value.context_tokens != plan.context
        || !sha(&value.nonce)
        || !(2..=16).contains(&value.concurrent_requests.len())
        || plan.parallel < 2
    {
        return Err("primary model qualification does not match this exact native cohort/model/context/approved plan".into());
    }
    let completion: Value =
        serde_json::from_str(&witness(root, &value.tool_completion)?).map_err(|e| e.to_string())?;
    if completion["model"] != plan.model_name
        || completion["usage"]["completion_tokens"]
            .as_u64()
            .unwrap_or(0)
            == 0
    {
        return Err("native tool qualification response belongs to a different model or generated no tokens".into());
    }
    let calls = completion["choices"][0]["message"]["tool_calls"]
        .as_array()
        .ok_or("qualified model did not emit native OpenAI tool calls")?;
    if !calls.iter().any(|call| {
        call["type"] == "function"
            && call["function"]["name"] == "mios_native_qualification"
            && call["function"]["arguments"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .is_some_and(|args| args["nonce"] == value.nonce)
    }) {
        return Err(
            "native tool-call qualification lacks the requested function and fresh nonce arguments"
                .into(),
        );
    }
    let log = witness(root, &value.context_log)?;
    let context = regex::Regex::new(r"n_ctx_slot\s*=\s*([0-9]+)").map_err(|e| e.to_string())?;
    if !context
        .captures_iter(&log)
        .any(|c| c[1].parse::<u64>().ok() == Some(plan.context))
    {
        return Err("model qualification lacks native actual context-slot evidence".into());
    }
    if value.schema == 2 {
        let request = value
            .context_request
            .as_ref()
            .ok_or("schema2 qualification requires an actual near-limit context request")?;
        if request.started_unix_ms >= request.finished_unix_ms
            || request.finished_unix_ms - request.started_unix_ms > 600000
        {
            return Err("invalid bounded actual context request".into());
        }
        let response: Value =
            serde_json::from_str(&witness(root, &request.response)?).map_err(|e| e.to_string())?;
        let prompt = response["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
        if response["model"] != plan.model_name
            || response["error"].is_object()
            || response["usage"]["completion_tokens"].as_u64().unwrap_or(0) == 0
            || response["choices"].as_array().is_none_or(|v| v.is_empty())
            || prompt < plan.context.saturating_sub(1024).max(1)
            || prompt >= plan.context
        {
            return Err("schema2 model did not complete an actual near-limit request in its configured context slot".into());
        }
    }
    for request in &value.concurrent_requests {
        if request.started_unix_ms >= request.finished_unix_ms
            || request.finished_unix_ms - request.started_unix_ms > 300000
        {
            return Err("invalid bounded concurrent request witness".into());
        }
        let response: Value =
            serde_json::from_str(&witness(root, &request.response)?).map_err(|e| e.to_string())?;
        if response["model"] != plan.model_name
            || response["usage"]["completion_tokens"].as_u64().unwrap_or(0) == 0
            || response["error"].is_object()
            || response["choices"]
                .as_array()
                .is_none_or(|choices| choices.is_empty())
        {
            return Err(
                "concurrent native qualification request did not complete on this model".into(),
            );
        }
    }
    let simultaneous=value.concurrent_slots.as_ref().ok_or("primary qualification requires simultaneous native slots; overlapping queued HTTP requests are transport only")?;
    let active_requests = value
        .concurrent_requests
        .iter()
        .filter(|r| {
            r.started_unix_ms <= simultaneous.captured_unix_ms
                && simultaneous.captured_unix_ms < r.finished_unix_ms
        })
        .count();
    let slots: Value =
        serde_json::from_str(&witness(root, &simultaneous.response)?).map_err(|e| e.to_string())?;
    let slots = slots
        .as_array()
        .ok_or("native concurrency witness must preserve actual /slots array")?;
    let mut occupied = BTreeSet::new();
    for slot in slots {
        if slot["is_processing"] == true {
            let id = slot["id"]
                .as_u64()
                .ok_or("busy native slot lacks its identity")?;
            if slot["n_ctx"].as_u64().is_none_or(|n| n < plan.context) || !occupied.insert(id) {
                return Err(
                    "simultaneous native slots do not preserve distinct per-slot context capacity"
                        .into(),
                );
            }
        }
    }
    if active_requests < 2 || occupied.len() < 2 || occupied.len() > plan.parallel as usize {
        return Err("primary qualification requires two genuinely occupied native slots during overlapping completed requests".into());
    }
    if !value.concurrent_requests.iter().enumerate().any(|(i, a)| {
        value.concurrent_requests.iter().skip(i + 1).any(|b| {
            a.started_unix_ms < b.finished_unix_ms && b.started_unix_ms < a.finished_unix_ms
        })
    }) {
        return Err(
            "native concurrency qualification has no overlapping completed requests".into(),
        );
    }
    Ok(())
}
fn require_primary_qualification(route_primary: bool, digest: Option<&str>) -> Result<(), String> {
    if route_primary && digest.is_none_or(|v| !sha(v)) {
        return Err("automatic primary sharing requires independently qualified native tool-call/context/concurrency evidence".into());
    }
    Ok(())
}
fn certified_cohort(
    c: &CohortCertification,
    native: &Policy,
    current: &Plan,
    server: &str,
    worker: &str,
) -> Result<(), String> {
    let schema = if current.devices.iter().any(|d| d.contract.is_some()) {
        2
    } else {
        1
    };
    if c.schema != schema
        || (schema == 2 && plan_configuration(&c.historical_plan)? != plan_configuration(current)?)
        || c.source_commit != native.source_commit
        || c.source_commit != current.source_commit
        || c.server_sha256 != server
        || c.worker_sha256 != worker
        || c.model_sha256 != current.model_sha256
        || c.historical_plan.source_commit != c.source_commit
        || c.historical_plan.model_sha256 != c.model_sha256
        || c.historical_plan
            .devices
            .iter()
            .map(|d| &d.machine)
            .collect::<BTreeSet<_>>()
            .len()
            < 2
        || !absolute(&c.runtime_proof)
    {
        return Err("initial failclosed certification does not match the exact current artifact/source/model cohort".into());
    }
    Ok(())
}
pub(super) fn certify(
    root: &Path,
    plan_path: &Path,
    proof_path: &Path,
    apply: bool,
) -> Result<Value, String> {
    let p = policy(root)?;
    let (native, _, _, models) = Policy::load(root)?;
    super::verify(root, &native)?;
    let plan: Plan = protected_json(root, plan_path)?;
    let model = Path::new(&plan.model);
    if !absolute(model)
        || !model.starts_with(&models)
        || hash_file(&rooted(root, model))? != plan.model_sha256
    {
        return Err("cohort certification model hash/path changed".into());
    }
    let certificate = CohortCertification {
        schema: if plan.devices.iter().any(|d| d.contract.is_some()) {
            2
        } else {
            1
        },
        source_commit: native.source_commit.clone(),
        server_sha256: hash_file(&rooted(root, &native.artifact_dir).join("llama-server"))?,
        worker_sha256: hash_file(&rooted(root, &native.artifact_dir).join("ggml-rpc-server"))?,
        model_sha256: plan.model_sha256.clone(),
        historical_plan: plan,
        runtime_proof: proof_path.into(),
        primary_qualification_sha256: if rooted(root, &p.qualification_file).exists() {
            Some(hash_file(&rooted(root, &p.qualification_file))?)
        } else {
            None
        },
    };
    if let Some(digest) = &certificate.primary_qualification_sha256 {
        qualified_primary(
            root,
            &p.qualification_file,
            &native,
            &certificate.historical_plan,
            digest,
        )?;
    }
    certified_cohort(
        &certificate,
        &native,
        &certificate.historical_plan,
        &certificate.server_sha256,
        &certificate.worker_sha256,
    )?;
    let mut historical = native.clone();
    historical.max_proof_age_s = u64::MAX;
    proof(
        root,
        &historical,
        &certificate.historical_plan,
        &rooted(root, proof_path),
    )?;
    let value = serde_json::to_value(certificate).map_err(|e| e.to_string())?;
    if apply {
        publicly_readable_json(&rooted(root, &p.certification_file), &value)?;
    }
    Ok(value)
}
pub(super) fn certification(root: &Path, native: &Policy, current: &Plan) -> Result<(), String> {
    let sharing = policy(root)?;
    let c: CohortCertification = protected_json(root, &sharing.certification_file)?;
    certified_cohort(
        &c,
        native,
        current,
        &hash_file(&rooted(root, &native.artifact_dir).join("llama-server"))?,
        &hash_file(&rooted(root, &native.artifact_dir).join("ggml-rpc-server"))?,
    )?;
    require_primary_qualification(
        sharing.route_primary,
        c.primary_qualification_sha256.as_deref(),
    )?;
    if let Some(digest) = &c.primary_qualification_sha256 {
        qualified_primary(root, &sharing.qualification_file, native, current, digest)?;
    }
    // Reaping a certification peer is the successful negative control. Its old
    // process sessions prove this immutable cohort's failure behavior only. They
    // are never presented as the current serving processes or a current lease.
    let mut historical_policy = native.clone();
    historical_policy.max_proof_age_s = u64::MAX;
    proof(
        root,
        &historical_policy,
        &c.historical_plan,
        &rooted(root, &c.runtime_proof),
    )
}
fn protected_json<T: for<'a> Deserialize<'a>>(root: &Path, path: &Path) -> Result<T, String> {
    serde_json::from_slice(&evidence(&rooted(root, path), None)?).map_err(|e| e.to_string())
}
fn binding(root: &Path, p: &SharingPolicy) -> Result<Binding, String> {
    let b: Binding = protected_json(root, &p.binding_file)?;
    validate_binding(&b)?;
    if b.schema == 2 {
        let (native, _, _, _) = Policy::load(root)?;
        for worker in &b.workers {
            worker
                .contract
                .as_ref()
                .ok_or("missing schema2 worker contract")?
                .validate(&native)?;
        }
    }
    require_primary_qualification(p.route_primary, b.primary_qualification_sha256.as_deref())?;
    if b.frontdoor_port != p.frontdoor_port {
        return Err("pinned native frontdoor port disagrees with SSOT".into());
    }
    Ok(b)
}
fn tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => u32::from(v) & 0xffc00000 == 0x64400000,
        IpAddr::V6(v) => v.octets()[..6] == [0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0],
    }
}
fn valid_process(p: &Process) -> bool {
    p.machine_id.len() == 32
        && p.machine_id.bytes().all(|c| c.is_ascii_hexdigit())
        && p.boot_id.len() == 36
        && p.boot_id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() || c == b'-')
        && p.process_id > 1
        && p.start_ticks > 0
        && sha(&p.executable_sha256)
}
fn validate_binding(b: &Binding) -> Result<(), String> {
    if ![1, 2].contains(&b.schema)
        || !valid_process(&b.coordinator)
        || !tailnet(b.tailnet_ip)
        || b.endpoint
            != format!(
                "http://{}/v1",
                SocketAddr::new(b.tailnet_ip, b.frontdoor_port)
            )
        || b.frontdoor_port == 0
        || b.model.is_empty()
        || b.model.len() > 128
        || b.model.chars().any(char::is_control)
        || b.source_commit.len() != 40
        || !b
            .source_commit
            .bytes()
            .all(|v| v.is_ascii_hexdigit() && !v.is_ascii_uppercase())
        || !sha(&b.model_sha256)
        || !sha(&b.plan_sha256)
        || !sha(&b.plan_config_sha256)
        || b.primary_qualification_sha256
            .as_deref()
            .is_some_and(|v| !sha(v))
        || !absolute(&b.frontdoor_config)
        || !sha(&b.frontdoor_config_sha256)
        || !(2..=16).contains(&b.workers.len())
        || !b.public_key.starts_with("ssh-ed25519 ")
        || b.public_key.contains(['\r', '\n'])
        || b.public_key.len() > 512
    {
        return Err("invalid pinned native shared-pool binding".into());
    }
    let mut machines = BTreeSet::new();
    let mut endpoints = BTreeSet::new();
    let mut sessions = BTreeSet::new();
    for w in &b.workers {
        backends::validate_runtime(w.runtime_session.as_ref(), w.contract.as_ref())?;
        if let Some(runtime) = &w.runtime_session {
            if w.session_id != backends::session_token(&w.process, runtime)? {
                return Err("schema2 worker session nonce does not bind the signed current kernel/container identity".into());
            }
        }
        if (b.schema == 2) != w.contract.is_some()
            || w.contract
                .as_ref()
                .is_some_and(|c| c.executable_sha256 != w.process.executable_sha256)
            || !valid_process(&w.process)
            || !(if w.contract.as_ref().is_some_and(|c| c.local_rpc) {
                w.endpoint.ip().is_loopback()
                    && w.process.machine_id == b.coordinator.machine_id
                    && w.process.boot_id == b.coordinator.boot_id
            } else {
                tailnet(w.endpoint.ip())
            })
            || w.endpoint.port() == 0
            || !sha(&w.session_id)
            || w.source_commit != b.source_commit
            || w.ssh_port == 0
            || w.ssh_target.len() > 256
            || w.ssh_target.starts_with('-')
            || !w.ssh_target.contains('@')
            || !w
                .ssh_target
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"@.:-_".contains(&c))
            || !machines.insert(&w.process.machine_id)
            || !endpoints.insert(w.endpoint)
            || !sessions.insert(&w.session_id)
        {
            return Err("shared-pool workers require distinct physical machines, sessions and trusted SSH targets".into());
        }
    }
    Ok(())
}
pub(super) fn process(pid: u32) -> Result<Process, String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|e| e.to_string())?;
    let (_, fields) = stat.rsplit_once(") ").ok_or("invalid process stat")?;
    // Fields starts at Linux stat field3. starttime is field22.
    let ticks = fields
        .split_whitespace()
        .nth(19)
        .ok_or("missing process start time")?
        .parse()
        .map_err(|_| "invalid process start time")?;
    Ok(Process {
        machine_id: fs::read_to_string("/etc/machine-id")
            .map_err(|e| e.to_string())?
            .trim()
            .into(),
        boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map_err(|e| e.to_string())?
            .trim()
            .into(),
        process_id: pid,
        start_ticks: ticks,
        executable_sha256: hash_file(Path::new(&format!("/proc/{pid}/exe")))?,
    })
}
pub(super) fn service_pid(unit: &str) -> Result<u32, String> {
    capture(
        Command::new("systemctl").args(["show", unit, "--property=MainPID", "--value"]),
        5,
    )?
    .trim()
    .parse::<u32>()
    .map_err(|_| "missing actual service process".into())
    .and_then(|pid| {
        if pid > 1 {
            Ok(pid)
        } else {
            Err("service is not running".into())
        }
    })
}
pub(super) fn starting_session(executable: &Path) -> Result<String, String> {
    let mut identity = process(std::process::id())?;
    // exec preserves PID/start_ticks; bind the executable that is about to replace us.
    identity.executable_sha256 = hash_file(executable)?;
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&identity).map_err(|e| e.to_string())?)
    ))
}
fn observed_available(unit: &str, reserve_mib: u64) -> Result<u64, String> {
    let available = crate::mem_admit::parse_available_mb(
        &fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?,
    )? * MIB;
    if available < reserve_mib * MIB {
        return Err("live worker host reserve was breached".into());
    }
    let memory = capture(
        Command::new("systemctl").args(["show", unit, "--property=MemoryCurrent", "--value"]),
        5,
    )?;
    available
        .checked_add(
            memory
                .trim()
                .parse::<u64>()
                .map_err(|_| "missing current worker cgroup memory")?,
        )
        .ok_or("available memory overflow".into())
}
fn journal_cursor(entry: &Value, identity: &Process, invocation: &str) -> Result<String, String> {
    // Journal JSON carries _PID as a string: compare against the same text, not a JSON number.
    let pid = identity.process_id.to_string();
    if entry["_PID"] != pid.as_str()
        || entry["_BOOT_ID"] != identity.boot_id.replace('-', "")
        || entry["_SYSTEMD_INVOCATION_ID"] != invocation
    {
        return Err(
            "native journal evidence belongs to an old process boot or service invocation".into(),
        );
    }
    entry["__CURSOR"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from)
        .ok_or("native journal witness has no cursor".into())
}
pub(super) fn journal_witness(
    unit: &str,
    identity: &Process,
    invocation: &str,
    started: u64,
    expression: &str,
) -> Result<String, String> {
    let raw = capture(
        Command::new("journalctl").args([
            "--no-pager",
            "--output=json",
            "-n",
            "1",
            "--unit",
            unit,
            &format!("_PID={}", identity.process_id),
            &format!("_BOOT_ID={}", identity.boot_id.replace('-', "")),
            &format!("_SYSTEMD_INVOCATION_ID={invocation}"),
            "--since",
            &format!("@{started}"),
            "--grep",
            expression,
        ]),
        5,
    )?;
    let entry: Value = serde_json::from_str(raw.trim())
        .map_err(|_| "current worker has no positive native compute journal witness")?;
    journal_cursor(&entry, identity, invocation)
}
pub(super) fn process_started(identity: &Process) -> Result<u64, String> {
    let hz = capture(Command::new("getconf").arg("CLK_TCK"), 5)?
        .trim()
        .parse::<u64>()
        .map_err(|_| "invalid kernel clock rate")?;
    let boot = fs::read_to_string("/proc/stat")
        .map_err(|e| e.to_string())?
        .lines()
        .find_map(|l| l.strip_prefix("btime ").and_then(|v| v.parse::<u64>().ok()))
        .ok_or("missing kernel boot time")?;
    boot.checked_add(
        identity
            .start_ticks
            .checked_div(hz)
            .ok_or("invalid kernel clock rate")?,
    )
    .ok_or("kernel start time overflow".into())
}
pub(super) fn session(root: &Path) -> Result<Value, String> {
    if root != Path::new("/") {
        return Err("worker session requires the live Linux root".into());
    }
    let (p, rpc, _, _) = Policy::load(root)?;
    super::verify(root, &p)?;
    if let Some(device) = backends::local_device(root, &p)? {
        if device.endpoint.port() != rpc {
            return Err("typed worker endpoint disagrees with SSOT RPC port".into());
        }
        return backends::session(root, &p, &device);
    }
    let pid = service_pid("llama-rpc-server.service")?;
    let identity = process(pid)?;
    if identity.executable_sha256 != hash_file(&p.artifact_dir.join("ggml-rpc-server"))? {
        return Err("actual worker executable does not match the native artifact".into());
    }
    let command = fs::read(format!("/proc/{pid}/cmdline")).map_err(|e| e.to_string())?;
    let args = command
        .split(|v| *v == 0)
        .filter(|v| !v.is_empty())
        .map(|v| String::from_utf8(v.to_vec()).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let argument = |key: &str| args.windows(2).find(|w| w[0] == key).map(|w| w[1].as_str());
    let bind: IpAddr = argument("--host")
        .ok_or("actual worker lacks its bound interface")?
        .parse()
        .map_err(|_| "invalid actual worker address")?;
    if !tailnet(bind)
        || argument("--port").and_then(|v| v.parse::<u16>().ok()) != Some(rpc)
        || argument("--device") != Some("CPU")
    {
        return Err(
            "actual worker command does not match the admitted internal mesh CPU endpoint".into(),
        );
    }
    // A session token is bound to kernel boot/process identity, never caller supplied flags.
    let session_id = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&identity).map_err(|e| e.to_string())?)
    );
    let started = process_started(&identity)?;
    let invocation = capture(
        Command::new("systemctl").args([
            "show",
            "llama-rpc-server.service",
            "--property=InvocationID",
            "--value",
        ]),
        5,
    )?
    .trim()
    .to_string();
    if invocation.len() != 32 || !invocation.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err("current native worker has no systemd invocation identity".into());
    }
    let graph = journal_witness(
        "llama-rpc-server.service",
        &identity,
        &invocation,
        started,
        r"\[graph_compute\].*n_nodes: [1-9][0-9]*,",
    )
    .ok();
    let allocated = journal_witness(
        "llama-rpc-server.service",
        &identity,
        &invocation,
        started,
        r"\[alloc_buffer\].*remote_ptr: 0x[1-9a-fA-F][0-9a-fA-F]*, remote_size: [1-9]",
    )
    .is_ok();
    Ok(
        json!({"session_started_unix_s":started,"native_allocation_witness":allocated,"native_graph_cursor":graph,"process":identity,"session_id":session_id,"source_commit":p.source_commit,"rpc_port":rpc,"bind_ip":bind,"available_bytes":observed_available("llama-rpc-server.service",p.host_reserve_mib)?}),
    )
}
fn ssh_worker(p: &SharingPolicy, w: &Worker) -> Result<Value, String> {
    let text = capture(
        Command::new("ssh").args([
            "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes",
            "-oUpdateHostKeys=no",
            "-oConnectTimeout=5",
            "-oIdentitiesOnly=yes",
            "-oClearAllForwardings=yes",
            "-oRequestTTY=no",
            "-oUserKnownHostsFile",
            p.ssh_known_hosts
                .to_str()
                .ok_or("invalid known hosts path")?,
            "-p",
            &w.ssh_port.to_string(),
            &w.ssh_target,
            "sudo -n /usr/bin/mios-gen distributed-inference worker-session",
        ]),
        10,
    )?;
    let state: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let actual: Process =
        serde_json::from_value(state["process"].clone()).map_err(|e| e.to_string())?;
    if actual.machine_id != w.process.machine_id
        || actual.executable_sha256 != w.process.executable_sha256
        || state["contract"] != serde_json::to_value(&w.contract).map_err(|e| e.to_string())?
        || state["source_commit"] != w.source_commit
        || state["rpc_port"].as_u64() != Some(u64::from(w.endpoint.port()))
        || state["bind_ip"] != w.endpoint.ip().to_string()
    {
        return Err("trusted SSH worker boot/process/session/source binding changed".into());
    }
    Ok(state)
}
fn stable_binding(binding: &Binding) -> Binding {
    let mut stable = binding.clone();
    stable.coordinator.boot_id.clear();
    stable.coordinator.process_id = 0;
    stable.coordinator.start_ticks = 0;
    stable.plan_sha256.clear();
    for worker in &mut stable.workers {
        worker.process.boot_id.clear();
        worker.process.process_id = 0;
        worker.process.start_ticks = 0;
        worker.session_id.clear();
        worker.runtime_session = None;
    }
    stable
}
pub(super) fn plan_configuration(plan: &Plan) -> Result<String, String> {
    let mut identity = serde_json::to_value(plan).map_err(|e| e.to_string())?;
    identity["plan_sha256"] = Value::String(String::new());
    for device in identity["devices"]
        .as_array_mut()
        .ok_or("missing native plan devices")?
    {
        let object = device.as_object_mut().ok_or("invalid native plan device")?;
        for key in [
            "available_bytes",
            "session_id",
            "session_started_unix_s",
            "observation",
        ] {
            object.remove(key);
        }
    }
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&identity).map_err(|e| e.to_string())?)
    ))
}
fn validate_lease(lease: &Lease, expected: &Binding, max_age: u64, at: u64) -> Result<(), String> {
    if lease.schema != expected.schema
        || lease.binding.schema != expected.schema
        || lease.namespace != NAMESPACE
        || stable_binding(&lease.binding) != stable_binding(expected)
        || lease.captured_unix_s > at.saturating_add(5)
        || lease.expires_unix_s <= at
        || lease.expires_unix_s <= lease.captured_unix_s
        || lease.expires_unix_s - lease.captured_unix_s > max_age
        || at.saturating_sub(lease.captured_unix_s) > max_age
        || !sha(&lease.nonce)
        || !sha(&lease.probe_response_sha256)
        || !(1..=2).contains(&lease.probe_tokens)
    {
        return Err(
            "shared-pool lease is expired or its pinned process/model/plan/worker binding changed"
                .into(),
        );
    }
    Ok(())
}
fn verify_signature_command(cmd: &mut Command) -> Result<(), String> {
    // Preserve the exact payload file already assigned to stdin. Generic native
    // capture intentionally redirects stdin to null, which SSHSIG cannot use.
    let output = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut child = cmd
        .stdout(output.try_clone().map_err(|e| e.to_string())?)
        .stderr(output)
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            return if status.success() {
                Ok(())
            } else {
                Err("native SSHSIG signature verification failed".into())
            };
        }
        if start.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("native SSHSIG verification timed out".into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}
fn verify_envelope(envelope: &Envelope, expected: &Binding, max_age: u64) -> Result<Lease, String> {
    if envelope.payload.len() + envelope.signature.len() > MAX_ENVELOPE
        || envelope.signature.len() > 4096
    {
        return Err("oversized native lease".into());
    }
    let lease: Lease = serde_json::from_str(&envelope.payload).map_err(|e| e.to_string())?;
    validate_binding(&lease.binding)?;
    validate_lease(&lease, expected, max_age, now())?;
    let mut allowed = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    writeln!(allowed, "mios-native-inference {}", expected.public_key)
        .map_err(|e| e.to_string())?;
    let mut signature = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    signature
        .write_all(envelope.signature.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut input = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    input
        .write_all(envelope.payload.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut cmd = Command::new("ssh-keygen");
    cmd.args(["-Y", "verify", "-f"])
        .arg(allowed.path())
        .args(["-I", "mios-native-inference", "-n", NAMESPACE, "-s"])
        .arg(signature.path())
        .stdin(File::open(input.path()).map_err(|e| e.to_string())?);
    verify_signature_command(&mut cmd)?;
    Ok(lease)
}
pub(super) fn verify(root: &Path, path: &Path) -> Result<Value, String> {
    let p = policy(root)?;
    let expected = binding(root, &p)?;
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_ENVELOPE as u64 {
        return Err("invalid native lease carrier".into());
    }
    let envelope: Envelope = load_json(path)?;
    let lease = verify_envelope(&envelope, &expected, p.max_age_s)?;
    Ok(
        json!({"state":"verified","endpoint":lease.binding.endpoint,"model":lease.binding.model,
        "expires_unix_s":lease.expires_unix_s,"plan_sha256":lease.binding.plan_sha256,"nonce":lease.nonce,"primary_qualified":lease.binding.primary_qualification_sha256.is_some()}),
    )
}
fn actual_probe(b: &Binding) -> Result<(String, u64), String> {
    // Probe through the public frontdoor whose exact root-owned configuration is pinned.
    // Failure invalidates the lease; there is no independent-model fallback in this producer.
    let body = json!({"model":b.model,"messages":[{"role":"user","content":"Reply with the number 42."}],
        "max_tokens":2,"temperature":0,"stream":false});
    let text = capture(
        Command::new("curl").args([
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "20",
            "--noproxy",
            "*",
            "--header",
            "Content-Type: application/json",
            "--data-binary",
            &body.to_string(),
            &format!("http://127.0.0.1:{}/v1/chat/completions", b.frontdoor_port),
        ]),
        22,
    )?;
    let response: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let tokens = response["usage"]["completion_tokens"]
        .as_u64()
        .filter(|n| (1..=2).contains(n))
        .ok_or("native completion probe generated no bounded tokens")?;
    if response["model"] != b.model || response["choices"].as_array().is_none_or(|v| v.is_empty()) {
        return Err("native shared frontdoor returned the wrong model or no completion".into());
    }
    Ok((format!("{:x}", Sha256::digest(text.as_bytes())), tokens))
}
fn current_progress(worker: &Worker, before: &str, after: &Value) -> Result<(), String> {
    if after["process"] != serde_json::to_value(&worker.process).map_err(|e| e.to_string())?
        || after["session_id"] != worker.session_id
        || after["runtime_session"]
            != serde_json::to_value(&worker.runtime_session).map_err(|e| e.to_string())?
        || after["contract"] != serde_json::to_value(&worker.contract).map_err(|e| e.to_string())?
        || after["native_allocation_witness"] != true
        || after["native_graph_cursor"]
            .as_str()
            .is_none_or(|cursor| cursor.is_empty() || cursor == before)
    {
        return Err(
            "a current worker did not perform positive native graph compute for the live probe"
                .into(),
        );
    }
    Ok(())
}
fn refreshed_workers(
    root: &Path,
    p: &SharingPolicy,
    native: &Policy,
    b: &mut Binding,
) -> Result<(Facts, Vec<String>), String> {
    let mut facts: Facts = protected_json(root, &native.facts_file)?;
    if facts.devices.len() != b.workers.len() {
        return Err("native worker cohort size changed".into());
    }
    let mut before_graphs = Vec::new();
    for (device, worker) in facts.devices.iter_mut().zip(&mut b.workers) {
        if device.endpoint != worker.endpoint
            || device.machine != worker.process.machine_id
            || device.contract != worker.contract
        {
            return Err("native shared worker order or stable machine identity changed".into());
        }
        let actual = if worker.process.machine_id == b.coordinator.machine_id {
            session(root)?
        } else {
            ssh_worker(p, worker)?
        };
        let current: Process =
            serde_json::from_value(actual["process"].clone()).map_err(|e| e.to_string())?;
        if current.machine_id != worker.process.machine_id
            || current.executable_sha256 != worker.process.executable_sha256
            || actual["contract"]
                != serde_json::to_value(&worker.contract).map_err(|e| e.to_string())?
            || actual["source_commit"] != worker.source_commit
            || actual["bind_ip"] != worker.endpoint.ip().to_string()
            || actual["rpc_port"].as_u64() != Some(u64::from(worker.endpoint.port()))
        {
            return Err("worker stable cohort changed".into());
        }
        worker.runtime_session =
            serde_json::from_value(actual["runtime_session"].clone()).map_err(|e| e.to_string())?;
        backends::validate_runtime(worker.runtime_session.as_ref(), worker.contract.as_ref())?;
        device.observation =
            serde_json::from_value(actual["observation"].clone()).map_err(|e| e.to_string())?;
        worker.process = current;
        worker.session_id = actual["session_id"]
            .as_str()
            .filter(|v| sha(v))
            .ok_or("invalid current worker session")?
            .to_string();
        device.session_id = worker.session_id.clone();
        device.session_started_unix_s = actual["session_started_unix_s"]
            .as_u64()
            .ok_or("missing current kernel session start")?;
        before_graphs.push(
            actual["native_graph_cursor"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        );
        device.available_bytes = actual["available_bytes"]
            .as_u64()
            .ok_or("worker lacks fresh memory admission")?;
    }
    facts.captured_unix_s = now();
    Ok((facts, before_graphs))
}
pub(super) fn publicly_readable_json(path: &Path, value: &Value) -> Result<(), String> {
    write_json(path, value)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn prepared_cohort(binding: &Binding, facts: &Facts) -> Result<(), String> {
    if binding.schema != 2 || facts.devices.len() != binding.workers.len() {
        return Err("typed native facts require a matching schema2 protected binding".into());
    }
    for (device, worker) in facts.devices.iter().zip(&binding.workers) {
        if device.machine != worker.process.machine_id
            || device.endpoint != worker.endpoint
            || device.contract.is_none()
            || device.contract != worker.contract
            || device.source_commit != worker.source_commit
            || !sha(&device.session_id)
            || device.session_started_unix_s == 0
        {
            return Err(
                "root-prepared schema2 facts changed their stable worker/artifact/endpoint cohort"
                    .into(),
            );
        }
    }
    Ok(())
}
pub(super) fn serving_facts(root: &Path, native: &Policy) -> Result<Facts, String> {
    let p = policy(root)?;
    if root != Path::new("/") || !p.producer {
        return Err("schema2 serving requires the actual admitted shared producer host".into());
    }
    // ExecStartPre=+shared-prepare performed privileged actual SSH/container/memory
    // validation. The unprivileged server consumes only its fresh protected result;
    // it cannot borrow root's private SSH credentials or Podman ownership context.
    let b = binding(root, &p)?;
    let facts: Facts = protected_json(root, &native.facts_file)?;
    fresh(facts.captured_unix_s, native.max_fact_age_s)?;
    prepared_cohort(&b, &facts)?;
    Ok(facts)
}
pub(super) fn prepare(root: &Path, apply: bool) -> Result<Value, String> {
    if !is_producer(root)? {
        return Ok(json!({"state":"shared_producer_disabled"}));
    }
    if root != Path::new("/") {
        return Err("shared worker preparation requires the live root".into());
    }
    let p = policy(root)?;
    let mut b = binding(root, &p)?;
    evidence(&p.ssh_known_hosts, None)?;
    let (native, rpc, http, models) = Policy::load(root)?;
    let (facts, _) = refreshed_workers(root, &p, &native, &mut b)?;
    let plan = checked_plan(root, &native, rpc, http, &models, &facts)?;
    certification(root, &native, &plan)?;
    if plan_configuration(&plan)? != b.plan_config_sha256 {
        return Err("prepared native plan changed its protected approved configuration".into());
    }
    if apply {
        publicly_readable_json(
            &native.facts_file,
            &serde_json::to_value(&facts).map_err(|e| e.to_string())?,
        )?;
    }
    Ok(json!({"state":"current_workers_admitted","plan_sha256":plan.plan_sha256,"applied":apply}))
}
fn sign(payload: String, key: &Path, namespace: &str) -> Result<Envelope, String> {
    let mut input = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    input
        .write_all(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    // ssh-keygen opens the existing root host key itself. Private key bytes are never read/exported.
    capture(
        Command::new("ssh-keygen")
            .args(["-Y", "sign", "-f"])
            .arg(key)
            .args(["-n", namespace])
            .arg(input.path()),
        5,
    )?;
    let signature_path = PathBuf::from(format!("{}.sig", input.path().display()));
    let signature = fs::read_to_string(&signature_path).map_err(|e| e.to_string())?;
    fs::remove_file(signature_path).map_err(|e| e.to_string())?;
    Ok(Envelope { payload, signature })
}
/// The receipt of this machine's heavy lane, signed for the other machines (lanes_resolver.py checks it).
pub(super) fn publish_primary(
    data: &toml::Value,
    file: &Path,
    receipt: &Value,
) -> Result<(), String> {
    let key = data
        .get("llamacpp")
        .and_then(|v| v.get("sharing"))
        .and_then(|v| v.get("signing_key"))
        .and_then(toml::Value::as_str)
        .ok_or("missing llamacpp.sharing.signing_key")?;
    let envelope = sign(receipt.to_string(), Path::new(key), PRIMARY_NAMESPACE)?;
    publicly_readable_json(
        file,
        &serde_json::to_value(envelope).map_err(|e| e.to_string())?,
    )
}
fn produce_inner(root: &Path, p: &SharingPolicy) -> Result<Value, String> {
    if root != Path::new("/") || !p.producer {
        return Err("shared-pool producer requires the admitted live producer host".into());
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::uid(&fs::metadata("/proc/self").map_err(|e| e.to_string())?)
        != 0
    {
        return Err("shared-pool signing is root only".into());
    }
    let mut b = binding(root, p)?;
    evidence(&p.ssh_known_hosts, None)?;
    let current_coordinator = process(service_pid("mios-llm-distributed.service")?)?;
    if current_coordinator.machine_id != b.coordinator.machine_id
        || current_coordinator.executable_sha256 != b.coordinator.executable_sha256
    {
        return Err("native coordinator stable machine/executable cohort changed".into());
    }
    b.coordinator = current_coordinator;
    if hash_file(&b.frontdoor_config)? != b.frontdoor_config_sha256 {
        return Err("native frontdoor configuration changed".into());
    }
    evidence(&b.frontdoor_config, Some(&b.frontdoor_config_sha256))?;
    let (native, rpc, http, models) = Policy::load(root)?;
    let (facts, before_graphs) = refreshed_workers(root, p, &native, &mut b)?;
    for worker in &b.workers {
        if worker.contract.as_ref().is_some_and(|c| c.local_rpc)
            && worker.runtime_session.as_ref().is_none_or(|s| {
                backends::network_namespace(b.coordinator.process_id).ok()
                    != Some(s.network_namespace)
            })
        {
            return Err(
                "local CUDA RPC does not share the current coordinator network namespace".into(),
            );
        }
    }
    let plan = checked_plan(root, &native, rpc, http, &models, &facts)?;
    certification(root, &native, &plan)?;
    if plan_configuration(&plan)? != b.plan_config_sha256
        || plan.model_sha256 != b.model_sha256
        || plan.model_name != b.model
        || plan.source_commit != b.source_commit
        || hash_file(&native.artifact_dir.join("llama-server"))? != b.coordinator.executable_sha256
    {
        return Err("native shared route does not match its admitted plan/model/executable".into());
    }
    let command = fs::read(format!("/proc/{}/cmdline", b.coordinator.process_id))
        .map_err(|e| e.to_string())?;
    let actual_args = command
        .split(|v| *v == 0)
        .filter(|v| !v.is_empty())
        .skip(1)
        .map(|v| String::from_utf8(v.to_vec()).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    if actual_args != plan.argv {
        return Err("actual coordinator model/plan arguments changed".into());
    }
    let certified: CohortCertification = protected_json(root, &p.certification_file)?;
    if certified.primary_qualification_sha256 != b.primary_qualification_sha256 {
        return Err("pinned model qualification does not match its certified native cohort".into());
    }
    b.plan_sha256 = plan.plan_sha256.clone();
    let (probe_response_sha256, probe_tokens) = actual_probe(&b)?;
    for (worker, before) in b.workers.iter().zip(before_graphs) {
        let after = if worker.process.machine_id == b.coordinator.machine_id {
            session(root)?
        } else {
            ssh_worker(p, worker)?
        };
        current_progress(worker, &before, &after)?;
    }
    // Check identities again after inference; a PID replacement during the request cannot get a lease.
    if process(b.coordinator.process_id)? != b.coordinator {
        return Err("coordinator changed during probe".into());
    }
    let mut entropy = [0u8; 32];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut entropy))
        .map_err(|e| e.to_string())?;
    let captured = now();
    let lease = Lease {
        schema: b.schema,
        namespace: NAMESPACE.into(),
        captured_unix_s: captured,
        expires_unix_s: captured + p.max_age_s,
        nonce: entropy.iter().map(|b| format!("{b:02x}")).collect(),
        binding: b,
        probe_response_sha256,
        probe_tokens,
    };
    let payload = serde_json::to_string(&lease).map_err(|e| e.to_string())?;
    let envelope = sign(payload, &p.signing_key, NAMESPACE)?;
    verify_envelope(&envelope, &lease.binding, p.max_age_s)?;
    serde_json::to_value(envelope).map_err(|e| e.to_string())
}
pub(super) fn produce(root: &Path, apply: bool) -> Result<Value, String> {
    let p = policy(root)?;
    let result = produce_inner(root, &p);
    match result {
        Ok(value) => {
            if apply {
                let path = rooted(root, &p.receipt_file);
                publicly_readable_json(&path, &value)?;
            }
            Ok(value)
        }
        Err(reason) if apply => {
            match fs::remove_file(rooted(root, &p.receipt_file)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
            Ok(json!({"state":"unverified","receipt_invalidated":true,"reason":reason}))
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn published_receipt_is_signed_by_this_machine() {
        let folder = tempfile::tempdir().unwrap();
        let (key, file) = (
            folder.path().join("key"),
            folder.path().join("primary.json"),
        );
        let keygen = |args: &[&str]| {
            Command::new("ssh-keygen")
                .args(args)
                .arg(&key)
                .status()
                .unwrap()
        };
        assert!(keygen(&["-q", "-t", "ed25519", "-N", "", "-C", "", "-f"]).success());
        let data: toml::Value = format!("[llamacpp.sharing]\nsigning_key = {key:?}")
            .parse()
            .unwrap();
        publish_primary(&data, &file, &json!({"model": "big"})).unwrap();
        let envelope: Envelope = load_json(&file).unwrap();
        assert_eq!(envelope.payload, r#"{"model":"big"}"#);
        let (allowed, signature, payload) = (
            folder.path().join("a"),
            folder.path().join("s"),
            folder.path().join("p"),
        );
        let public = fs::read_to_string(folder.path().join("key.pub")).unwrap();
        fs::write(&allowed, format!("peer {public}")).unwrap();
        fs::write(&signature, envelope.signature).unwrap();
        let verify = |text: &str| {
            fs::write(&payload, text).unwrap();
            Command::new("ssh-keygen")
                .args(["-Y", "verify", "-I", "peer", "-n", PRIMARY_NAMESPACE, "-f"])
                .arg(&allowed)
                .arg("-s")
                .arg(&signature)
                .stdin(File::open(&payload).unwrap())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        assert!(verify(&envelope.payload) && !verify(r#"{"model":"other"}"#));
    }
    fn fixture() -> Binding {
        let process = Process {
            machine_id: "a".repeat(32),
            boot_id: "11111111-1111-1111-1111-111111111111".into(),
            process_id: 42,
            start_ticks: 123,
            executable_sha256: "a".repeat(64),
        };
        let workers = (1..=2)
            .map(|n| Worker {
                process: Process {
                    machine_id: format!("{n:032x}"),
                    ..process.clone()
                },
                endpoint: format!("100.64.0.{n}:8550").parse().unwrap(),
                session_id: format!("{n:064x}"),
                source_commit: "a".repeat(40),
                ssh_target: format!("mios@100.64.0.{n}"),
                ssh_port: 22,
                contract: None,
                runtime_session: None,
            })
            .collect();
        Binding {
            schema: 1,
            coordinator: process,
            tailnet_ip: "100.64.0.1".parse().unwrap(),
            endpoint: "http://100.64.0.1:8500/v1".into(),
            frontdoor_port: 8500,
            model: "mios-distributed".into(),
            source_commit: "a".repeat(40),
            model_sha256: "b".repeat(64),
            plan_sha256: "c".repeat(64),
            plan_config_sha256: "e".repeat(64),
            primary_qualification_sha256: None,
            frontdoor_config: "/etc/mios/llama-swap.yaml".into(),
            frontdoor_config_sha256: "d".repeat(64),
            workers,
            public_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest".into(),
        }
    }
    fn lease(b: Binding) -> Lease {
        Lease {
            schema: b.schema,
            namespace: NAMESPACE.into(),
            captured_unix_s: 100,
            expires_unix_s: 220,
            nonce: "a".repeat(64),
            binding: b,
            probe_response_sha256: "b".repeat(64),
            probe_tokens: 2,
        }
    }
    fn typed_fixture() -> Binding {
        let mut b = fixture();
        b.schema = 2;
        let devices = backends::fixture_devices();
        b.source_commit = devices[0].source_commit.clone();
        b.coordinator.machine_id = devices[1].machine.clone();
        for (worker, device) in b.workers.iter_mut().zip(devices) {
            worker.process.machine_id = device.machine;
            worker.process.executable_sha256 =
                device.contract.as_ref().unwrap().executable_sha256.clone();
            worker.endpoint = device.endpoint;
            worker.source_commit = b.source_commit.clone();
            worker.runtime_session = Some(backends::RuntimeSession {
                unit_invocation: "a".repeat(32),
                network_namespace: 42,
                container_id: if device.backend == "cuda" {
                    Some("b".repeat(64))
                } else {
                    None
                },
            });
            worker.contract = device.contract;
            worker.session_id =
                backends::session_token(&worker.process, worker.runtime_session.as_ref().unwrap())
                    .unwrap();
        }
        validate_binding(&b).unwrap();
        b
    }
    #[test]
    fn schema2_current_gpu_progress_cannot_reuse_an_old_container_or_graph() {
        let worker = typed_fixture().workers.remove(1);
        let mut after = json!({"process":worker.process,"session_id":worker.session_id,"runtime_session":worker.runtime_session,
            "contract":worker.contract,"native_allocation_witness":true,"native_graph_cursor":"new-own-probe"});
        current_progress(&worker, "old-graph", &after).unwrap();
        assert!(current_progress(&worker, "new-own-probe", &after).is_err());
        after["runtime_session"]["container_id"] = json!("f".repeat(64));
        assert!(current_progress(&worker, "old-graph", &after).is_err());
        assert!(current_progress(&worker, "old-graph", &Value::Null).is_err());
    }
    #[test]
    fn unprivileged_serve_accepts_only_protected_prepared_stable_cohort_after_restart() {
        let b = typed_fixture();
        let mut facts = Facts {
            captured_unix_s: now(),
            model: "/usr/share/mios/llamacpp/models/test.gguf".into(),
            devices: backends::fixture_devices(),
        };
        // Root prepare refreshes ephemeral sessions without rewriting stable consumer pins.
        for (i, device) in facts.devices.iter_mut().enumerate() {
            device.session_id = format!("{:064x}", i + 100);
        }
        prepared_cohort(&b, &facts).unwrap();
        facts.devices[1].contract.as_mut().unwrap().tensor_cache = true;
        assert!(prepared_cohort(&b, &facts).is_err());
        facts.devices[1].contract = None;
        assert!(prepared_cohort(&b, &facts).is_err());
    }
    #[test]
    fn schema2_old_nonce_cannot_rebind_a_new_container_even_in_signed_metadata() {
        let mut b = typed_fixture();
        b.workers[1].runtime_session.as_mut().unwrap().container_id = Some("f".repeat(64));
        assert!(validate_binding(&b).unwrap_err().contains("nonce"));
        let w = &mut b.workers[1];
        w.session_id =
            backends::session_token(&w.process, w.runtime_session.as_ref().unwrap()).unwrap();
        validate_binding(&b).unwrap();
    }
    #[test]
    fn schema2_loopback_gpu_is_only_on_the_current_coordinator_machine_and_boot() {
        let mut b = typed_fixture();
        b.workers[1].process.boot_id = "22222222-2222-2222-2222-222222222222".into();
        assert!(validate_binding(&b).is_err());
        let mut b = typed_fixture();
        b.workers[1].process.machine_id = "f".repeat(32);
        assert!(validate_binding(&b).is_err());
        let mut b = typed_fixture();
        b.workers[1].runtime_session = None;
        assert!(validate_binding(&b).is_err());
    }
    #[test]
    fn refuses_changed_boot_process_model_plan_worker_and_endpoint() {
        let expected = fixture();
        validate_binding(&expected).unwrap();
        let mut value = lease(expected.clone());
        assert!(validate_lease(&value, &expected, 120, 101).is_ok());
        value.binding.coordinator.executable_sha256 = "f".repeat(64);
        assert!(validate_lease(&value, &expected, 120, 101).is_err());
        value = lease(expected.clone());
        value.binding.workers[1].process.machine_id = "f".repeat(32);
        assert!(validate_lease(&value, &expected, 120, 101).is_err());
        value = lease(expected.clone());
        value.binding.model_sha256 = "f".repeat(64);
        assert!(validate_lease(&value, &expected, 120, 101).is_err());
        value = lease(expected.clone());
        value.binding.plan_config_sha256 = "f".repeat(64);
        assert!(validate_lease(&value, &expected, 120, 101).is_err());
        value = lease(expected.clone());
        value.binding.endpoint = "http://100.64.0.2:8500/v1".into();
        assert!(validate_binding(&value.binding).is_err());
    }
    #[test]
    fn reused_pid_cannot_replay_a_prior_service_invocation_journal() {
        let identity = fixture().coordinator;
        let invocation = "a".repeat(32);
        let mut entry = json!({"_PID":identity.process_id.to_string(),"_BOOT_ID":identity.boot_id.replace('-',""),"_SYSTEMD_INVOCATION_ID":invocation,"__CURSOR":"current-positive-graph"});
        journal_cursor(&entry, &identity, &invocation).unwrap();
        entry["_SYSTEMD_INVOCATION_ID"] = json!("b".repeat(32));
        assert!(journal_cursor(&entry, &identity, &invocation).is_err());
        entry["_SYSTEMD_INVOCATION_ID"] = json!(invocation);
        entry["_BOOT_ID"] = json!("f".repeat(32));
        assert!(journal_cursor(&entry, &identity, &invocation).is_err());
    }
    #[test]
    fn native_primary_qualification_requires_actual_tool_context_and_concurrent_responses() {
        qualification_controls(super::super::tests::fixture(), 1);
        qualification_controls(super::super::tests::typed_fixture(), 2);
    }
    fn qualification_controls(
        (root, mut native, mut facts): (tempfile::TempDir, Policy, Facts),
        schema: u64,
    ) {
        native.parallel = 2;
        if schema == 2 {
            native.worker_memory_mib = 1280;
            facts.devices[0].admitted_bytes = 1280 * MIB;
            facts.devices[0].available_bytes = (native.host_reserve_mib + 1280) * MIB;
            facts.devices[0]
                .contract
                .as_mut()
                .unwrap()
                .host_memory_max_bytes = 1280 * MIB;
            facts.devices[0]
                .observation
                .as_mut()
                .unwrap()
                .host_available_bytes = (native.host_reserve_mib + 1280) * MIB;
            facts.devices[1].admitted_bytes = 20480 * MIB;
            facts.devices[1].available_bytes = 21504 * MIB;
            let backends::Backend::Cuda { vram_max_bytes, .. } =
                &mut facts.devices[1].contract.as_mut().unwrap().backend
            else {
                unreachable!()
            };
            *vram_max_bytes = 20480 * MIB;
            let o = facts.devices[1].observation.as_mut().unwrap();
            o.native_free_vram_bytes = Some(21504 * MIB);
            o.nvml_free_vram_bytes = Some(21504 * MIB);
        }
        let plan = super::super::tests::make_plan(root.path(), &native, &facts).unwrap();
        fs::create_dir(root.path().join("qualification")).unwrap();
        let put = |name: &str, text: &str| {
            let path = root.path().join("qualification").join(name);
            fs::write(&path, text).unwrap();
            json!({"path":format!("/qualification/{name}"),"sha256":hash_file(&path).unwrap()})
        };
        let nonce = "e".repeat(64);
        let tools=json!({"model":plan.model_name,"usage":{"completion_tokens":2},"choices":[{"message":{"tool_calls":[{"type":"function","function":{"name":"mios_native_qualification","arguments":json!({"nonce":nonce}).to_string()}}]}}]}).to_string();
        let completion =
            json!({"model":plan.model_name,"usage":{"completion_tokens":2},"choices":[{"message":{"content":"ready"}}]}).to_string();
        let mut value = json!({"schema":schema,"source_commit":native.source_commit,"server_sha256":hash_file(&rooted(root.path(),&native.artifact_dir).join("llama-server")).unwrap(),
            "worker_sha256":hash_file(&rooted(root.path(),&native.artifact_dir).join("ggml-rpc-server")).unwrap(),"model_sha256":plan.model_sha256,"plan_config_sha256":plan_configuration(&plan).unwrap(),"context_tokens":plan.context,"nonce":nonce,
            "tool_completion":put("tool.json",&tools),"context_log":put("context.log",&format!("n_ctx_slot = {}\n",plan.context)),"concurrent_requests":[
            {"started_unix_ms":1000,"finished_unix_ms":2000,"response":put("a.json",&completion)},
            {"started_unix_ms":1500,"finished_unix_ms":2500,"response":put("b.json",&completion)}],
            "concurrent_slots":{"captured_unix_ms":1750,"response":put("simultaneous-slots.json",&json!([
                {"id":0,"is_processing":true,"n_ctx":plan.context},{"id":1,"is_processing":true,"n_ctx":plan.context}]).to_string())},
            "context_request":{"started_unix_ms":1000,"finished_unix_ms":3000,"response":put("near-limit.json",&json!({"model":plan.model_name,
                "usage":{"prompt_tokens":plan.context-128,"completion_tokens":1},"choices":[{"message":{"content":"ready"}}]}).to_string())}});
        let path = root.path().join("qualification/proof.json");
        let write = |value: &Value| {
            fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
            hash_file(&path).unwrap()
        };
        qualified_primary(
            root.path(),
            Path::new("/qualification/proof.json"),
            &native,
            &plan,
            &write(&value),
        )
        .unwrap();
        let original_slots = value["concurrent_slots"].clone();
        value["concurrent_slots"]["response"]=put("queued-slots.json",&json!([
            {"id":0,"is_processing":true,"n_ctx":plan.context},{"id":1,"is_processing":false,"n_ctx":plan.context}]).to_string());
        assert!(qualified_primary(
            root.path(),
            Path::new("/qualification/proof.json"),
            &native,
            &plan,
            &write(&value)
        )
        .unwrap_err()
        .contains("genuinely occupied"));
        value["concurrent_slots"] = original_slots.clone();
        value["concurrent_slots"]["response"]=put("half-context-slots.json",&json!([
            {"id":0,"is_processing":true,"n_ctx":plan.context/2},{"id":1,"is_processing":true,"n_ctx":plan.context/2}]).to_string());
        assert!(qualified_primary(
            root.path(),
            Path::new("/qualification/proof.json"),
            &native,
            &plan,
            &write(&value)
        )
        .unwrap_err()
        .contains("per-slot context"));
        value["concurrent_slots"] = original_slots;
        let mut single: Plan =
            serde_json::from_value(serde_json::to_value(&plan).unwrap()).unwrap();
        single.parallel = 1;
        assert!(qualified_primary(
            root.path(),
            Path::new("/qualification/proof.json"),
            &native,
            &single,
            &write(&value)
        )
        .is_err());
        if schema == 2 {
            let context_request = value["context_request"].clone();
            value["context_request"] = Value::Null;
            assert!(qualified_primary(
                root.path(),
                Path::new("/qualification/proof.json"),
                &native,
                &plan,
                &write(&value)
            )
            .unwrap_err()
            .contains("context request"));
            value["context_request"] = context_request;
        }
        value["tool_completion"] = put(
            "tool.json",
            &tools.replace(&plan.model_name, "different-model"),
        );
        assert!(qualified_primary(
            root.path(),
            Path::new("/qualification/proof.json"),
            &native,
            &plan,
            &write(&value)
        )
        .unwrap_err()
        .contains("different model"));
        value["tool_completion"] = put("tool.json", &tools);
        value["concurrent_requests"][1]["started_unix_ms"] = json!(2100);
        assert!(qualified_primary(
            root.path(),
            Path::new("/qualification/proof.json"),
            &native,
            &plan,
            &write(&value)
        )
        .unwrap_err()
        .contains("overlapping"));
        value["concurrent_requests"][1]["started_unix_ms"] = json!(1500);
        value["tool_completion"] = put(
            "tool.json",
            &tools.replace("mios_native_qualification", "different_function"),
        );
        assert!(qualified_primary(
            root.path(),
            Path::new("/qualification/proof.json"),
            &native,
            &plan,
            &write(&value)
        )
        .unwrap_err()
        .contains("tool-call"));
    }
    #[test]
    fn transport_qualification_cannot_activate_unqualified_primary_model() {
        assert!(require_primary_qualification(false, None).is_ok());
        assert!(require_primary_qualification(true, None).is_err());
        assert!(require_primary_qualification(true, Some("caller-says-tools-work")).is_err());
        assert!(require_primary_qualification(true, Some(&"a".repeat(64))).is_ok());
        let mut b = fixture();
        b.primary_qualification_sha256 = Some("a".repeat(64));
        assert!(validate_lease(&lease(b), &fixture(), 120, 101).is_err());
    }
    #[test]
    fn refuses_expired_future_single_machine_and_long_lifetime() {
        let b = fixture();
        assert!(validate_lease(&lease(b.clone()), &b, 120, 220).is_err());
        assert!(validate_lease(&lease(b.clone()), &b, 120, 90).is_err());
        let mut l = lease(b.clone());
        l.expires_unix_s = 221;
        assert!(validate_lease(&l, &b, 120, 101).is_err());
        let mut b = fixture();
        b.workers[1].process.machine_id = b.workers[0].process.machine_id.clone();
        assert!(validate_binding(&b).is_err());
    }
    #[test]
    fn certification_survives_reaped_sessions_but_live_compute_cannot_be_replayed() {
        certification_lifecycle(super::super::tests::fixture(), 1);
        certification_lifecycle(super::super::tests::typed_fixture(), 2);
    }
    fn certification_lifecycle(
        (root, native, mut facts): (tempfile::TempDir, Policy, Facts),
        schema: u64,
    ) {
        let historical = super::super::tests::make_plan(root.path(), &native, &facts).unwrap();
        let proof_path = super::super::tests::receipt(root.path(), &native, &historical);
        let certificate = CohortCertification {
            schema,
            source_commit: native.source_commit.clone(),
            server_sha256: hash_file(
                &rooted(root.path(), &native.artifact_dir).join("llama-server"),
            )
            .unwrap(),
            worker_sha256: hash_file(
                &rooted(root.path(), &native.artifact_dir).join("ggml-rpc-server"),
            )
            .unwrap(),
            model_sha256: historical.model_sha256.clone(),
            historical_plan: historical,
            runtime_proof: "/proof/certification.json".into(),
            primary_qualification_sha256: None,
        };
        for (index, worker) in facts.devices.iter_mut().enumerate() {
            worker.session_id = format!("{:064x}", index + 100);
            worker.session_started_unix_s = now();
        }
        let current = super::super::tests::make_plan(root.path(), &native, &facts).unwrap();
        assert_ne!(certificate.historical_plan.plan_sha256, current.plan_sha256);
        assert_eq!(
            plan_configuration(&certificate.historical_plan).unwrap(),
            plan_configuration(&current).unwrap()
        );
        assert!(proof(root.path(), &native, &current, &proof_path).is_err());
        certified_cohort(
            &certificate,
            &native,
            &current,
            &certificate.server_sha256,
            &certificate.worker_sha256,
        )
        .unwrap();
        if schema == 2 {
            let original = facts.devices[1].contract.clone();
            if let Some(backends::Contract {
                backend: backends::Backend::Cuda { image_id, .. },
                ..
            }) = &mut facts.devices[1].contract
            {
                *image_id = "f".repeat(64);
            }
            let changed = super::super::tests::make_plan(root.path(), &native, &facts).unwrap();
            assert!(certified_cohort(
                &certificate,
                &native,
                &changed,
                &certificate.server_sha256,
                &certificate.worker_sha256
            )
            .is_err());
            facts.devices[1].contract = original;
        }
        let mut archived = native.clone();
        archived.max_proof_age_s = u64::MAX;
        proof(
            root.path(),
            &archived,
            &certificate.historical_plan,
            &proof_path,
        )
        .unwrap();
        let worker = fixture().workers.remove(0);
        let mut observed = json!({"process":worker.process,"session_id":worker.session_id,"native_allocation_witness":true,"native_graph_cursor":"new-own-probe-cursor"});
        current_progress(&worker, "old-certification-cursor", &observed).unwrap();
        assert!(current_progress(&worker, "new-own-probe-cursor", &observed).is_err());
        observed["process"]["start_ticks"] = json!(1);
        assert!(current_progress(&worker, "old-certification-cursor", &observed).is_err());
        assert!(current_progress(&worker, "old-certification-cursor", &Value::Null).is_err());
        assert!(certified_cohort(
            &certificate,
            &native,
            &current,
            &"f".repeat(64),
            &certificate.worker_sha256
        )
        .is_err());
    }
    #[test]
    fn sshsig_positive_and_tamper_controls() {
        signed_restart_controls(fixture());
        signed_restart_controls(typed_fixture());
    }
    fn signed_restart_controls(mut b: Binding) {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("key");
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(status.success());
        b.public_key = fs::read_to_string(key.with_extension("pub"))
            .unwrap()
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        // The old sessions are reaped. Stable trust accepts newly signed current
        // boot/PID/start/session/plan bindings without manually repinning consumers.
        let mut restarted = b.clone();
        restarted.coordinator.process_id += 10;
        restarted.coordinator.start_ticks += 10;
        restarted.coordinator.boot_id = "22222222-2222-2222-2222-222222222222".into();
        restarted.plan_sha256 = "f".repeat(64);
        for worker in &mut restarted.workers {
            worker.process.process_id += 10;
            worker.process.start_ticks += 10;
            worker.session_id = "e".repeat(64);
            if let Some(runtime) = &mut worker.runtime_session {
                runtime.unit_invocation = "f".repeat(32);
                if runtime.container_id.is_some() {
                    runtime.container_id = Some("f".repeat(64));
                }
            }
            if worker.contract.as_ref().is_some_and(|c| c.local_rpc) {
                worker.process.boot_id = restarted.coordinator.boot_id.clone();
            }
        }
        for (index, worker) in restarted.workers.iter_mut().enumerate() {
            worker.session_id = if let Some(runtime) = &worker.runtime_session {
                backends::session_token(&worker.process, runtime).unwrap()
            } else {
                if index == 1 {
                    "f".repeat(64)
                } else {
                    "e".repeat(64)
                }
            };
        }
        let mut l = lease(restarted);
        l.captured_unix_s = now();
        l.expires_unix_s = l.captured_unix_s + 120;
        let payload = serde_json::to_string(&l).unwrap();
        let file = dir.path().join("payload");
        fs::write(&file, &payload).unwrap();
        assert!(Command::new("ssh-keygen")
            .args(["-Y", "sign", "-f"])
            .arg(&key)
            .args(["-n", NAMESPACE])
            .arg(&file)
            .status()
            .unwrap()
            .success());
        let mut envelope = Envelope {
            payload,
            signature: fs::read_to_string(dir.path().join("payload.sig")).unwrap(),
        };
        verify_envelope(&envelope, &b, 120).unwrap();
        let mut wrong_signer = b.clone();
        wrong_signer.public_key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDifferentSigner".into();
        assert!(verify_envelope(&envelope, &wrong_signer, 120).is_err());
        for change in ["model", "plan", "image", "backend"] {
            let mut expected = b.clone();
            match change {
                "model" => expected.model_sha256 = "f".repeat(64),
                "plan" => expected.plan_config_sha256 = "f".repeat(64),
                "image" => {
                    if let Some(contract) = &mut expected.workers[1].contract {
                        if let backends::Backend::Cuda { image_id, .. } = &mut contract.backend {
                            *image_id = "f".repeat(64);
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    }
                }
                "backend" => {
                    if let Some(contract) = &mut expected.workers[1].contract {
                        contract.backend = backends::Backend::Cpu {};
                    } else {
                        continue;
                    }
                }
                _ => unreachable!(),
            }
            assert!(
                verify_envelope(&envelope, &expected, 120).is_err(),
                "must reject changed {change}"
            );
        }
        let original = envelope.payload.clone();
        envelope.payload = envelope
            .payload
            .replace("\"process_id\":52", "\"process_id\":42");
        assert!(verify_envelope(&envelope, &b, 120).is_err());
        envelope.payload = original;
        envelope.payload = envelope
            .payload
            .replace("\"probe_tokens\":2", "\"probe_tokens\":1");
        assert!(verify_envelope(&envelope, &b, 120).is_err());
    }
}
