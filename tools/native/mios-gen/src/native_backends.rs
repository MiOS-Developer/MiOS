// AI-hint: Schema2 native CPU/CUDA RPC contracts bind per-worker artifacts, protected OCI provenance, current kernel/container sessions and separate host RAM/VRAM admission.
// AI-related: distributed_inference.rs, native_sharing.rs, usr/share/mios/llamacpp/native/README.md
use super::*;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Contract {
    pub schema: u64,
    pub unit: String,
    pub executable: PathBuf,
    pub executable_sha256: String,
    pub host_memory_max_bytes: u64,
    pub host_reserve_bytes: u64,
    pub host_workspace_bytes: u64,
    pub tensor_cache: bool,
    pub split_weight: u64,
    pub local_rpc: bool,
    pub backend: Backend,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
// A one-per-runtime receipt value, never stored in bulk: boxing the CUDA fields would only add
// indirection to every pattern match and serde path.
#[allow(clippy::large_enum_variant)]
pub(super) enum Backend {
    Cpu {},
    Cuda {
        image: String,
        image_id: String,
        container: String,
        plugin: PathBuf,
        plugin_sha256: String,
        abi_receipt: PathBuf,
        abi_receipt_sha256: String,
        backend_api_version: u64,
        device_uuid: String,
        driver_version: String,
        vram_max_bytes: u64,
        vram_reserve_bytes: u64,
        vram_workspace_bytes: u64,
    },
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    pub host_available_bytes: u64,
    pub host_owned_bytes: u64,
    pub native_free_vram_bytes: Option<u64>,
    pub nvml_free_vram_bytes: Option<u64>,
    pub owned_vram_bytes: Option<u64>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct RuntimeSession {
    pub unit_invocation: String,
    pub network_namespace: u64,
    pub container_id: Option<String>,
}
fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}
fn digest_image(s: &str) -> bool {
    s.rsplit_once("@sha256:").is_some_and(|(name, hash)| {
        name.contains('/')
            && !name.starts_with('-')
            && !name.chars().any(char::is_whitespace)
            && sha(hash)
    })
}
fn add(a: u64, b: u64) -> Result<u64, String> {
    a.checked_add(b).ok_or("backend memory overflow".into())
}
fn mul(a: u64, b: u64) -> Result<u64, String> {
    a.checked_mul(b).ok_or("backend memory overflow".into())
}
impl Contract {
    pub fn kind(&self) -> &'static str {
        match self.backend {
            Backend::Cpu {} => "cpu",
            Backend::Cuda { .. } => "cuda",
        }
    }
    pub fn validate(&self, p: &Policy) -> Result<(), String> {
        if self.schema != 2
            || !token(&self.unit)
            || !self.unit.ends_with(".service")
            || !absolute(&self.executable)
            || !self.executable.starts_with("/usr/libexec/mios")
            || !sha(&self.executable_sha256)
            || self.split_weight == 0
            || self.split_weight > 1_048_576
            || self.host_memory_max_bytes < 512 * MIB
            || self.host_memory_max_bytes > 1_048_576 * MIB
            || self.host_reserve_bytes < p.host_reserve_mib * MIB
            || self.host_workspace_bytes < p.workspace_mib_per_device * MIB
            || self.host_workspace_bytes >= self.host_memory_max_bytes
        {
            return Err("invalid schema2 worker artifact/host budget contract".into());
        }
        match &self.backend {
            Backend::Cpu {} => {
                if self.host_memory_max_bytes > p.worker_memory_mib * MIB {
                    return Err("schema2 CPU reservation exceeds the SSOT worker RAM limit".into());
                }
            }
            Backend::Cuda {
                image,
                image_id,
                container,
                plugin,
                plugin_sha256,
                abi_receipt,
                abi_receipt_sha256,
                backend_api_version,
                device_uuid,
                driver_version,
                vram_max_bytes,
                vram_reserve_bytes,
                vram_workspace_bytes,
            } => {
                if !digest_image(image)
                    || !sha(image_id)
                    || !token(container)
                    || !container.starts_with("mios-")
                    || !absolute(plugin)
                    || plugin.parent() != self.executable.parent()
                    || plugin.file_name().and_then(|n| n.to_str()) != Some("libggml-rpc.so")
                    || self.executable.file_name().and_then(|n| n.to_str())
                        != Some("ggml-rpc-server")
                    || !sha(plugin_sha256)
                    || !absolute(abi_receipt)
                    || !sha(abi_receipt_sha256)
                    || *backend_api_version != 3
                    || !device_uuid.starts_with("GPU-")
                    || !token(device_uuid)
                    || !token(driver_version)
                    || *vram_max_bytes == 0
                    || *vram_max_bytes > 1_048_576 * MIB
                    || *vram_reserve_bytes < p.native_vram_reserve_mib * MIB
                    || *vram_reserve_bytes == 0
                    || *vram_workspace_bytes < 256 * MIB
                    || *vram_workspace_bytes >= *vram_max_bytes
                    || self.tensor_cache
                {
                    return Err("invalid pinned CUDA OCI/API/device/VRAM contract; GPU tensor-file cache is not admitted".into());
                }
            }
        }
        Ok(())
    }
    pub fn admit(&self, d: &Device, p: &Policy) -> Result<(), String> {
        self.validate(p)?;
        if d.backend != self.kind() {
            return Err("worker backend disagrees with its typed artifact".into());
        }
        let o = d
            .observation
            .as_ref()
            .ok_or("schema2 worker lacks current separate RAM/VRAM observations")?;
        if o.host_available_bytes < self.host_reserve_bytes
            || o.host_owned_bytes > self.host_memory_max_bytes
            || add(self.host_memory_max_bytes, self.host_reserve_bytes)?
                > add(o.host_available_bytes, o.host_owned_bytes)?
        {
            return Err("schema2 worker host RAM reserve or cgroup budget is unavailable".into());
        }
        let capacity = match &self.backend {
            Backend::Cpu {} => {
                if o.native_free_vram_bytes.is_some()
                    || o.nvml_free_vram_bytes.is_some()
                    || o.owned_vram_bytes.is_some()
                    || d.admitted_bytes != self.host_memory_max_bytes
                {
                    return Err("CPU admission must use host RAM only".into());
                }
                add(o.host_available_bytes, o.host_owned_bytes)?
            }
            Backend::Cuda {
                vram_max_bytes,
                vram_reserve_bytes,
                ..
            } => {
                let native = o
                    .native_free_vram_bytes
                    .ok_or("missing actual native CUDA free VRAM")?;
                let nvml = o
                    .nvml_free_vram_bytes
                    .ok_or("missing independent driver free VRAM")?;
                let own = o
                    .owned_vram_bytes
                    .ok_or("missing PID/UUID-bound GPU ownership")?;
                if native < *vram_reserve_bytes
                    || nvml < *vram_reserve_bytes
                    || own > *vram_max_bytes
                    || d.admitted_bytes != *vram_max_bytes
                    || add(*vram_max_bytes, *vram_reserve_bytes)? > add(native.min(nvml), own)?
                {
                    return Err(
                        "schema2 CUDA VRAM budget or independent reserve is unavailable".into(),
                    );
                }
                add(native.min(nvml), own)?
            }
        };
        if d.available_bytes != capacity {
            return Err(
                "schema2 effective capacity does not match current backend observations".into(),
            );
        }
        Ok(())
    }
    pub fn argv(&self, endpoint: SocketAddr, threads: u64) -> Vec<String> {
        let mut args = vec![
            "--host".into(),
            endpoint.ip().to_string(),
            "--port".into(),
            endpoint.port().to_string(),
            "--device".into(),
            if self.kind() == "cpu" { "CPU" } else { "CUDA0" }.into(),
            "--threads".into(),
            threads.to_string(),
        ];
        if self.tensor_cache {
            args.push("--cache".into());
        }
        args
    }
}

// Reproduce source713's f32 upper_bound placement, including output as layer N.
// Shared inputs stay on the coordinator CPU; separate output tensors follow N.
pub(super) fn reservations(
    g: &Geometry,
    devices: &[Device],
    p: &Policy,
) -> Result<Vec<u64>, String> {
    if p.source_commit != "713fee7fb05ceb2d5850dece2233019254da2055"
        || g.architecture != "granite"
        || g.input_weights == 0
        || g.output_weights == 0
        || g.unplaced_weights != 0
        || !p.context.is_multiple_of(256)
    {
        return Err("schema2 placement currently requires verified untied Granite input/output tensor geometry".into());
    }
    let total: f32 = devices
        .iter()
        .map(|d| d.contract.as_ref().map_or(0.0, |c| c.split_weight as f32))
        .sum();
    if !total.is_finite() || total <= 0.0 {
        return Err("invalid typed layer split".into());
    }
    let mut accum = 0f32;
    let cumulative: Vec<_> = devices
        .iter()
        .map(|d| {
            accum += d.contract.as_ref().unwrap().split_weight as f32;
            accum / total
        })
        .collect();
    let choose = |index: usize| {
        cumulative
            .iter()
            .position(|v| *v > index as f32 / (g.layer_weights.len() + 1) as f32)
            .ok_or("native layer placement exceeds devices")
    };
    let mut weights = vec![0u64; devices.len()];
    let mut largest = vec![0u64; devices.len()];
    let mut q8_kv = vec![0u64; devices.len()];
    let mut f16_kv = vec![0u64; devices.len()];
    for (index, bytes) in g.layer_weights.iter().enumerate() {
        let slot = choose(index)?;
        weights[slot] = add(weights[slot], *bytes)?;
        largest[slot] = largest[slot].max(g.layer_largest_tensor[index]);
        // kv_widths is K+V width. q8_0 has 34 bytes per32 values.
        let width = g.kv_widths[index];
        if !g.kv_key_widths[index].is_multiple_of(32)
            || !g.kv_value_widths[index].is_multiple_of(32)
        {
            return Err("schema2 q8 K/V cache rows are not independently block aligned".into());
        }
        let elements = mul(mul(width, p.context)?, p.parallel)?;
        q8_kv[slot] = add(q8_kv[slot], mul(elements / 32, 34)?)?;
        f16_kv[slot] = add(f16_kv[slot], mul(elements, 2)?)?;
    }
    let output = choose(g.layer_weights.len())?;
    weights[output] = add(weights[output], g.output_weights)?;
    largest[output] = largest[output].max(g.output_largest_tensor);
    devices.iter().enumerate().map(|(i,d)| {
        let c = d.contract.as_ref().ok_or("mixed schema1/schema2 workers")?;
        c.admit(d, p)?;
        match &c.backend {
            Backend::Cpu {} => {
                let copies = if c.tensor_cache {2} else {1};
                let required = add(add(mul(weights[i], copies)?, f16_kv[i])?, c.host_workspace_bytes)?;
                if required > c.host_memory_max_bytes { return Err("whole native CPU layers/cache/F16-KV bound/workspace exceed host RAM reservation".into()); }
                Ok(required)
            }
            Backend::Cuda { vram_max_bytes, vram_workspace_bytes, .. } => {
                let host = add(mul(largest[i], 2)?, c.host_workspace_bytes)?;
                let vram = add(add(weights[i], q8_kv[i])?, *vram_workspace_bytes)?;
                if host > c.host_memory_max_bytes || vram > *vram_max_bytes {
                    return Err("whole native CUDA layers/q8-KV/workspace or bounded tensor transfer exceed separate RAM/VRAM reservations".into());
                }
                Ok(vram)
            }
        }
    }).collect()
}
fn protected_file(path: &Path, hash: &str) -> Result<(), String> {
    evidence(path, Some(hash)).map(|_| ())
}
fn image(c: &Contract, source: &str) -> Result<Value, String> {
    let Backend::Cuda {
        image, image_id, ..
    } = &c.backend
    else {
        return Err("CUDA image required".into());
    };
    let raw = capture(Command::new("podman").args(["image", "inspect", image]), 10)?;
    let values: Vec<Value> = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let v = values.first().ok_or("missing pinned CUDA image")?;
    if v["Id"] != *image_id
        || v["Config"]["Labels"]["org.opencontainers.image.revision"] != source
        || v["Os"] != "linux"
        || v["Architecture"] != "amd64"
        || !v["RepoDigests"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r == image))
    {
        return Err("actual immutable CUDA OCI digest/image/source/architecture changed".into());
    }
    Ok(v.clone())
}
pub(super) fn verify_artifact(c: &Contract, p: &Policy) -> Result<(), String> {
    c.validate(p)?;
    protected_file(&c.executable, &c.executable_sha256)?;
    if let Backend::Cuda {
        image: expected_image,
        plugin,
        plugin_sha256,
        abi_receipt,
        abi_receipt_sha256,
        ..
    } = &c.backend
    {
        protected_file(plugin, plugin_sha256)?;
        let abi: Value = serde_json::from_slice(&evidence(abi_receipt, Some(abi_receipt_sha256))?)
            .map_err(|e| e.to_string())?;
        if abi["state"] != "abi_and_native_loader_verified"
            || abi["source_commit"] != p.source_commit
            || abi["base_image"] != *expected_image
            || abi["manifest_files"]["libggml-rpc.so"] != *plugin_sha256
            || abi["manifest_files"]["ggml-rpc-server"] != c.executable_sha256
        {
            return Err("protected GNU-TLS ABI receipt does not bind this exact native CUDA artifact cohort".into());
        }
        image(c, &p.source_commit)?;
    } else if hash_file(&p.artifact_dir.join("ggml-rpc-server"))? != c.executable_sha256 {
        return Err("CPU worker differs from the verified source cohort".into());
    }
    Ok(())
}
fn unit_value(unit: &str, key: &str) -> Result<String, String> {
    Ok(capture(
        Command::new("systemctl").args(["show", unit, &format!("--property={key}"), "--value"]),
        5,
    )?
    .trim()
    .into())
}
pub(super) fn network_namespace(pid: u32) -> Result<u64, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(format!("/proc/{pid}/ns/net"))
            .map(|m| m.ino())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        Err("native worker requires Linux network namespaces".into())
    }
}
fn args(pid: u32) -> Result<Vec<String>, String> {
    fs::read(format!("/proc/{pid}/cmdline"))
        .map_err(|e| e.to_string())?
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .skip(1)
        .map(|b| String::from_utf8(b.to_vec()).map_err(|e| e.to_string()))
        .collect()
}
fn driver_memory(c: &Contract, pid: Option<u32>) -> Result<(u64, u64), String> {
    let Backend::Cuda {
        device_uuid,
        driver_version,
        ..
    } = &c.backend
    else {
        return Err("CUDA device required".into());
    };
    let raw = capture(
        Command::new("nvidia-smi").args([
            "--id",
            device_uuid,
            "--query-gpu=uuid,driver_version,memory.free",
            "--format=csv,noheader,nounits",
        ]),
        5,
    )?;
    let row: Vec<_> = raw.trim().split(',').map(str::trim).collect();
    if row.len() != 3 || row[0] != device_uuid || row[1] != driver_version {
        return Err("actual GPU UUID/driver changed".into());
    }
    let nvml = mul(row[2].parse().map_err(|_| "unavailable driver VRAM")?, MIB)?;
    let raw = capture(
        Command::new("nvidia-smi").args([
            "--query-compute-apps=pid,gpu_uuid,used_gpu_memory",
            "--format=csv,noheader,nounits",
        ]),
        5,
    )?;
    let mut own = 0;
    for row in raw.lines() {
        let r: Vec<_> = row.split(',').map(str::trim).collect();
        if pid.is_some() && r.len() == 3 && r[0].parse::<u32>().ok() == pid && r[1] != device_uuid {
            return Err("native worker acquired an unapproved physical GPU".into());
        }
        if pid.is_some() && r.len() == 3 && r[0].parse::<u32>().ok() == pid && r[1] == device_uuid {
            own = add(
                own,
                mul(
                    r[2].parse()
                        .map_err(|_| "GPU process memory is unavailable")?,
                    MIB,
                )?,
            )?;
        }
    }
    Ok((nvml, own))
}
fn native_rpc_memory(listing: &str, endpoint: SocketAddr) -> Result<u64, String> {
    let pattern = format!(
        r"(?m)^\s*RPC0: {} \(([0-9]+) MiB, ([0-9]+) MiB free\)\s*$",
        regex::escape(&endpoint.to_string())
    );
    let regex = regex::Regex::new(&pattern).map_err(|e| e.to_string())?;
    let matches: Vec<_> = regex.captures_iter(listing).collect();
    if matches.len() != 1
        || listing
            .lines()
            .filter(|line| line.trim_start().starts_with("RPC"))
            .count()
            != 1
    {
        return Err(
            "actual native RPC worker did not report one exact endpoint/device memory observation"
                .into(),
        );
    }
    let total = matches[0][1]
        .parse::<u64>()
        .map_err(|_| "invalid native RPC total memory")?;
    let free = matches[0][2]
        .parse::<u64>()
        .map_err(|_| "invalid native RPC free memory")?;
    if free > total || total == 0 {
        return Err("invalid native RPC memory geometry".into());
    }
    mul(free, MIB)
}
fn gpu_memory(c: &Contract, pid: u32, p: &Policy, d: &Device) -> Result<(u64, u64, u64), String> {
    // Source713 common_print_available_devices calls the RPC worker's actual
    // ggml_backend_dev_memory. The pinned CPU controller needs no extra CUDA
    // context, container exec helper or writable cgroup for this read-only probe.
    let listing = capture(
        Command::new(p.artifact_dir.join("llama-server")).args([
            "--rpc",
            &d.endpoint.to_string(),
            "--list-devices",
        ]),
        p.probe_timeout_s,
    )?;
    let native = native_rpc_memory(&listing, d.endpoint)?;
    // Query after native GET_DEVICE_MEMORY created the worker's own CUDA context.
    let (nvml, own) = driver_memory(c, Some(pid))?;
    if own == 0 {
        return Err(
            "native CUDA memory has no independently witnessed current PID/physical-UUID ownership"
                .into(),
        );
    }
    Ok((native, nvml, own))
}
fn container(c: &Contract) -> Result<(Value, u32), String> {
    let Backend::Cuda {
        container,
        image_id,
        ..
    } = &c.backend
    else {
        return Err("CUDA container required".into());
    };
    let raw = capture(
        Command::new("podman").args(["container", "inspect", container]),
        10,
    )?;
    let rows: Vec<Value> = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let v = rows
        .into_iter()
        .next()
        .ok_or("CUDA worker container absent")?;
    let pid = v["State"]["Pid"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 1)
        .ok_or("CUDA worker has no live kernel PID")?;
    if v["State"]["Running"] != true
        || v["Image"] != *image_id
        || !v["Id"].as_str().is_some_and(sha)
        || v["HostConfig"]["NetworkMode"] != "host"
        || v["HostConfig"]["Privileged"] != false
        || v["HostConfig"]["ReadonlyRootfs"] != true
        || v["HostConfig"]["CgroupParent"] != unit_value(&c.unit, "ControlGroup")?
        || v["HostConfig"]["Memory"].as_u64() != Some(c.host_memory_max_bytes)
        || v["HostConfig"]["MemorySwap"].as_u64() != Some(c.host_memory_max_bytes)
    {
        return Err(
            "CUDA container identity/image/network/cgroup/host memory confinement changed".into(),
        );
    }
    let security = v["HostConfig"]["SecurityOpt"]
        .as_array()
        .ok_or("CUDA container lacks security policy")?;
    if !security.iter().any(|v| v == "no-new-privileges")
        || security
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.starts_with("label=disable")))
    {
        return Err("CUDA worker requires no-new-privileges and enforcing container labels".into());
    }
    let expected_mount = c
        .executable
        .parent()
        .ok_or("missing protected native artifact directory")?;
    let mounts = v["Mounts"]
        .as_array()
        .ok_or("CUDA worker has no protected artifact bind")?;
    if mounts.len() != 1
        || mounts[0]["Destination"] != "/proof-native"
        || mounts[0]["Source"] != expected_mount.to_string_lossy().as_ref()
        || mounts[0]["RW"] != false
        || v["Config"]["Labels"]["mios.native.invocation"] != unit_value(&c.unit, "InvocationID")?
    {
        return Err("CUDA worker bind or current service invocation label changed".into());
    }
    let env = v["Config"]["Env"]
        .as_array()
        .ok_or("CUDA worker environment missing")?;
    for expected in [
        "LD_LIBRARY_PATH=/app",
        "GGML_BACKEND_PATH=/proof-native/libggml-rpc.so",
        "GGML_RPC_NO_RDMA=1",
        "GGML_RPC_DEBUG=2",
    ] {
        let key = expected.split_once('=').unwrap().0;
        let matches: Vec<_> = env
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| s.split_once('=').is_some_and(|(k, _)| k == key))
            .collect();
        if matches != [expected] {
            return Err("CUDA worker native loader/protocol environment changed".into());
        }
    }
    if env
        .iter()
        .filter_map(Value::as_str)
        .any(|s| s.starts_with("LD_PRELOAD="))
    {
        return Err("CUDA worker cannot preload foreign native libraries".into());
    }
    let status = fs::read_to_string(format!("/proc/{pid}/status")).map_err(|e| e.to_string())?;
    if !status.lines().any(|s| {
        s.strip_prefix("CapEff:")
            .is_some_and(|v| v.trim() == "0000000000000000")
    }) || !status.lines().any(|s| {
        s.strip_prefix("NoNewPrivs:")
            .is_some_and(|v| v.trim() == "1")
    }) {
        return Err(
            "CUDA worker has unexpected effective capabilities or privilege escalation".into(),
        );
    }
    let group = unit_value(&c.unit, "ControlGroup")?;
    let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).map_err(|e| e.to_string())?;
    if !cgroup.lines().any(|line| {
        line.strip_prefix("0::")
            .is_some_and(|g| g == group || g.starts_with(&format!("{group}/")))
    }) {
        return Err("actual CUDA worker memory is outside its admitted parent cgroup".into());
    }
    if hash_file(&PathBuf::from(format!(
        "/proc/{pid}/root/proof-native/libggml-rpc.so"
    )))? != match &c.backend {
        Backend::Cuda { plugin_sha256, .. } => plugin_sha256.clone(),
        _ => unreachable!(),
    } {
        return Err("actual CUDA worker plugin differs from the protected cohort".into());
    }
    Ok((v, pid))
}
pub(super) fn local_device(root: &Path, p: &Policy) -> Result<Option<Device>, String> {
    let path = rooted(root, &p.facts_file);
    if !path.exists() {
        return Ok(None);
    }
    let facts: Facts =
        serde_json::from_slice(&evidence(&path, None)?).map_err(|e| e.to_string())?;
    if !facts.devices.iter().any(|d| d.contract.is_some()) {
        return Ok(None);
    }
    let machine = fs::read_to_string(rooted(root, Path::new("/etc/machine-id")))
        .map_err(|e| e.to_string())?;
    let mut matches = facts
        .devices
        .into_iter()
        .filter(|d| d.machine == machine.trim());
    let d = matches
        .next()
        .ok_or("schema2 facts omit this worker machine")?;
    if matches.next().is_some() || d.contract.is_none() {
        return Err("ambiguous or incomplete schema2 local worker".into());
    }
    Ok(Some(d))
}
pub(super) fn session_token(
    identity: &sharing::Process,
    runtime: &RuntimeSession,
) -> Result<String, String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(identity, runtime)).map_err(|e| e.to_string())?)
    ))
}
fn session_valid(s: &RuntimeSession, c: &Contract) -> bool {
    s.unit_invocation.len() == 32
        && s.unit_invocation.bytes().all(|v| v.is_ascii_hexdigit())
        && s.network_namespace > 0
        && match c.backend {
            Backend::Cpu {} => s.container_id.is_none(),
            Backend::Cuda { .. } => s.container_id.as_deref().is_some_and(sha),
        }
}
pub(super) fn session(root: &Path, p: &Policy, d: &Device) -> Result<Value, String> {
    if root != Path::new("/") {
        return Err("schema2 worker session requires live root".into());
    }
    let c = d.contract.as_ref().ok_or("typed worker contract missing")?;
    endpoint(c, d)?;
    verify_artifact(c, p)?;
    let (pid, container_id) = match c.backend {
        Backend::Cpu {} => (sharing::service_pid(&c.unit)?, None),
        Backend::Cuda { .. } => {
            let (v, pid) = container(c)?;
            (
                pid,
                Some(v["Id"].as_str().ok_or("container identity missing")?.into()),
            )
        }
    };
    let identity = sharing::process(pid)?;
    if identity.machine_id != d.machine
        || identity.executable_sha256 != c.executable_sha256
        || args(pid)? != c.argv(d.endpoint, p.worker_threads)
        || unit_value(&c.unit, "MemoryMax")?.parse::<u64>().ok() != Some(c.host_memory_max_bytes)
        || unit_value(&c.unit, "MemorySwapMax")? != "0"
    {
        return Err("schema2 actual worker process/argv/host cgroup limit changed".into());
    }
    let runtime = RuntimeSession {
        unit_invocation: unit_value(&c.unit, "InvocationID")?,
        network_namespace: network_namespace(pid)?,
        container_id,
    };
    if !session_valid(&runtime, c)
        || (c.local_rpc
            && (!d.endpoint.ip().is_loopback()
                || runtime.network_namespace != network_namespace(std::process::id())?))
    {
        return Err("schema2 worker local transport/session identity is invalid".into());
    }
    let session_id = session_token(&identity, &runtime)?;
    let host_free = crate::mem_admit::parse_available_mb(
        &fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?,
    )? * MIB;
    let host_owned = unit_value(&c.unit, "MemoryCurrent")?
        .parse()
        .map_err(|_| "invalid current worker cgroup memory")?;
    let (native, nvml, owned) = match c.backend {
        Backend::Cpu {} => (None, None, None),
        Backend::Cuda { .. } => {
            let (a, b, c) = gpu_memory(c, pid, p, d)?;
            (Some(a), Some(b), Some(c))
        }
    };
    let observation = Observation {
        host_available_bytes: host_free,
        host_owned_bytes: host_owned,
        native_free_vram_bytes: native,
        nvml_free_vram_bytes: nvml,
        owned_vram_bytes: owned,
    };
    let available_bytes = match (native, nvml, owned) {
        (Some(a), Some(b), Some(o)) => add(a.min(b), o)?,
        _ => add(host_free, host_owned)?,
    };
    let mut actual = d.clone();
    actual.available_bytes = available_bytes;
    actual.observation = Some(observation.clone());
    c.admit(&actual, p)?;
    let started = sharing::process_started(&identity)?;
    let graph = journal(
        c,
        &identity,
        &runtime,
        started,
        r"\[graph_compute\].*n_nodes: [1-9][0-9]*,",
    )
    .ok();
    let allocated = journal(
        c,
        &identity,
        &runtime,
        started,
        r"\[alloc_buffer\].*remote_ptr: 0x[1-9a-fA-F][0-9a-fA-F]*, remote_size: [1-9]",
    )
    .is_ok();
    Ok(
        json!({"process":identity,"session_id":session_id,"runtime_session":runtime,"contract":c,
        "observation":observation,"available_bytes":available_bytes,"session_started_unix_s":started,
        "native_allocation_witness":allocated,"native_graph_cursor":graph,"source_commit":p.source_commit,
        "rpc_port":d.endpoint.port(),"bind_ip":d.endpoint.ip()}),
    )
}
fn journal(
    c: &Contract,
    identity: &sharing::Process,
    session: &RuntimeSession,
    started: u64,
    expression: &str,
) -> Result<String, String> {
    if session.container_id.is_none() {
        return sharing::journal_witness(
            &c.unit,
            identity,
            &session.unit_invocation,
            started,
            expression,
        );
    }
    let id = session.container_id.as_ref().unwrap();
    let raw = capture(
        Command::new("journalctl").args([
            "--no-pager",
            "--output=json",
            "-n",
            "1",
            &format!("CONTAINER_ID_FULL={id}"),
            &format!("_BOOT_ID={}", identity.boot_id.replace('-', "")),
            "--since",
            &format!("@{started}"),
            "--grep",
            expression,
        ]),
        5,
    )?;
    let entry: Value = serde_json::from_str(raw.trim())
        .map_err(|_| "current CUDA worker has no native journal witness")?;
    if entry["CONTAINER_ID_FULL"] != *id || entry["_BOOT_ID"] != identity.boot_id.replace('-', "") {
        return Err("CUDA graph witness belongs to another container or boot".into());
    }
    entry["__CURSOR"]
        .as_str()
        .filter(|v| !v.is_empty())
        .map(String::from)
        .ok_or("CUDA journal cursor missing".into())
}
pub(super) fn validate_runtime(
    s: Option<&RuntimeSession>,
    c: Option<&Contract>,
) -> Result<(), String> {
    match (s, c) {
        (None, None) => Ok(()),
        (Some(s), Some(c)) if session_valid(s, c) => Ok(()),
        _ => Err(
            "typed artifact requires a complete current kernel/container runtime session".into(),
        ),
    }
}

fn endpoint(c: &Contract, d: &Device) -> Result<(), String> {
    let trusted = if c.local_rpc {
        d.endpoint.ip().is_loopback()
    } else {
        matches!(d.endpoint.ip(),IpAddr::V4(ip) if tailnet(ip))
    };
    if !trusted || d.endpoint.port() == 0 || d.source_commit.len() != 40 || d.backend != c.kind() {
        return Err(
            "schema2 worker requires its typed native backend and internal mesh/local endpoint"
                .into(),
        );
    }
    Ok(())
}
pub(super) fn worker(root: &Path, p: &Policy, d: &Device, exec: bool) -> Result<Value, String> {
    let c = d.contract.as_ref().ok_or("schema2 contract missing")?;
    endpoint(c, d)?;
    if d.source_commit != p.source_commit {
        return Err("worker source cohort changed".into());
    }
    if root != Path::new("/") {
        return Err("schema2 worker requires live root".into());
    }
    verify_artifact(c, p)?;
    let free = crate::mem_admit::parse_available_mb(
        &fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?,
    )? * MIB;
    if free < add(c.host_memory_max_bytes, c.host_reserve_bytes)? {
        return Err(
            "fresh schema2 worker host RAM cannot reserve its full cgroup plus host floor".into(),
        );
    }
    if unit_value(&c.unit, "MemoryMax")?.parse::<u64>().ok() != Some(c.host_memory_max_bytes)
        || unit_value(&c.unit, "MemorySwapMax")? != "0"
    {
        return Err(
            "schema2 worker unit does not enforce the approved exact RAM/no-swap limit".into(),
        );
    }
    let worker_args = c.argv(d.endpoint, p.worker_threads);
    let mut command = match &c.backend {
        Backend::Cpu {} => {
            let mut cmd = Command::new(&c.executable);
            cmd.args(&worker_args);
            cmd
        }
        Backend::Cuda {
            image,
            container,
            plugin,
            device_uuid,
            ..
        } => {
            // Never replace or reap an unowned existing container. Native free-memory admission
            // is repeated by session() immediately after this empty worker starts, before tensors.
            if capture(
                Command::new("podman").args(["container", "exists", container]),
                5,
            )
            .is_ok()
            {
                return Err("schema2 CUDA worker container name is already owned".into());
            }
            let (free, own) = driver_memory(c, None)?;
            let Backend::Cuda {
                vram_max_bytes,
                vram_reserve_bytes,
                ..
            } = &c.backend
            else {
                unreachable!()
            };
            if own != 0 || free < add(*vram_max_bytes, *vram_reserve_bytes)? {
                return Err("fresh independent driver VRAM cannot reserve the full schema2 CUDA budget and floor".into());
            }
            let parent = unit_value(&c.unit, "ControlGroup")?;
            if !parent.starts_with('/') || parent == "/" {
                return Err("missing exact parent worker cgroup".into());
            }
            let mut cmd = Command::new("podman");
            cmd.args([
                "--cgroup-manager=cgroupfs",
                "run",
                "--rm",
                "--pull=never",
                "--network=host",
                "--read-only",
                "--read-only-tmpfs=false",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--log-driver=journald",
                "--pids-limit=128",
            ])
            .args([
                "--name",
                container,
                "--cgroup-parent",
                &parent,
                "--memory",
                &c.host_memory_max_bytes.to_string(),
                "--memory-swap",
                &c.host_memory_max_bytes.to_string(),
                "--device",
                &format!("nvidia.com/gpu={device_uuid}"),
                "--tmpfs",
                "/tmp:rw,nosuid,nodev,noexec,size=128m",
                "--env",
                "LD_LIBRARY_PATH=/app",
                "--env",
                "GGML_BACKEND_PATH=/proof-native/libggml-rpc.so",
                "--env",
                "GGML_RPC_NO_RDMA=1",
                "--env",
                "GGML_RPC_DEBUG=2",
                "--volume",
                &format!(
                    "{}:/proof-native:ro",
                    plugin
                        .parent()
                        .ok_or("CUDA plugin parent missing")?
                        .display()
                ),
                "--label",
                &format!(
                    "mios.native.invocation={}",
                    unit_value(&c.unit, "InvocationID")?
                ),
                "--entrypoint",
                "/proof-native/ggml-rpc-server",
                image,
            ])
            .args(&worker_args);
            cmd
        }
    };
    command
        .env("GGML_RPC_NO_RDMA", "1")
        .env("GGML_RPC_DEBUG", "2");
    if exec {
        match c.backend {
            Backend::Cpu {} => {
                let identity = sharing::process(std::process::id())?;
                let runtime = RuntimeSession {
                    unit_invocation: unit_value(&c.unit, "InvocationID")?,
                    network_namespace: network_namespace(std::process::id())?,
                    container_id: None,
                };
                let mut target = identity;
                target.executable_sha256 = c.executable_sha256.clone();
                let nonce = session_token(&target, &runtime)?;
                eprintln!("MIOS_RPC_SESSION nonce={} source_commit={} endpoint={} pid={} started_unix_s={}",nonce,p.source_commit,d.endpoint,target.process_id,sharing::process_started(&target)?);
                replace(command)?;
            }
            Backend::Cuda { .. } => {
                let mut child = command
                    .stdin(Stdio::null())
                    .spawn()
                    .map_err(|e| e.to_string())?;
                let start = Instant::now();
                let result = loop {
                    if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                        break Err(format!(
                            "owned CUDA worker exited before admission: {status}"
                        ));
                    }
                    match session(root, p, d) {
                        Ok(current) => break Ok(current),
                        Err(reason) if start.elapsed() > Duration::from_secs(15) => {
                            break Err(reason)
                        }
                        Err(_) => thread::sleep(Duration::from_millis(100)),
                    }
                };
                let current = match result {
                    Ok(current) => current,
                    Err(reason) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        // container() checks immutable image, service invocation label and cgroup.
                        // Only the exact witnessed owned ID may be stopped after failed startup.
                        if let Ok((v, _)) = container(c) {
                            if let Some(id) = v["Id"].as_str() {
                                let _ = capture(
                                    Command::new("podman").args(["stop", "--time", "5", id]),
                                    8,
                                );
                            }
                        }
                        return Err(reason);
                    }
                };
                eprintln!("MIOS_RPC_SESSION nonce={} source_commit={} endpoint={} pid={} started_unix_s={}",
                    current["session_id"].as_str().ok_or("missing current CUDA session")?,p.source_commit,d.endpoint,
                    current["process"]["process_id"],current["session_started_unix_s"]);
                let witnessed: sharing::Process =
                    serde_json::from_value(current["process"].clone())
                        .map_err(|e| e.to_string())?;
                let owned_id = current["runtime_session"]["container_id"]
                    .as_str()
                    .ok_or("owned CUDA container identity missing")?
                    .to_string();
                loop {
                    if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                        if !status.success() {
                            return Err(format!("owned CUDA RPC worker exited: {status}"));
                        }
                        break;
                    }
                    let safe = (|| {
                        if sharing::process(witnessed.process_id)? != witnessed {
                            return Err("owned CUDA kernel process changed".into());
                        }
                        let (free, own) = driver_memory(c, Some(witnessed.process_id))?;
                        let Backend::Cuda {
                            vram_max_bytes,
                            vram_reserve_bytes,
                            ..
                        } = &c.backend
                        else {
                            unreachable!()
                        };
                        let host_free = crate::mem_admit::parse_available_mb(
                            &fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?,
                        )? * MIB;
                        if own > *vram_max_bytes
                            || free < *vram_reserve_bytes
                            || host_free < c.host_reserve_bytes
                        {
                            return Err("owned CUDA worker breached its VRAM cap or independent host/VRAM reserve".into());
                        }
                        Ok::<(), String>(())
                    })();
                    if let Err(reason) = safe {
                        if let Ok((v, _)) = container(c) {
                            if v["Id"] == owned_id {
                                let _ = capture(
                                    Command::new("podman").args(["stop", "--time", "5", &owned_id]),
                                    8,
                                );
                            }
                        }
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(reason);
                    }
                    thread::sleep(Duration::from_millis(500));
                }
            }
        }
    }
    Ok(
        json!({"state":"worker_host_admitted_requires_current_native_device_check","schema":2,"contract":c,"argv":worker_args}),
    )
}

#[cfg(test)]
pub(super) fn fixture_devices() -> Vec<Device> {
    tests::fixture().2
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn fixture() -> (Policy, Geometry, Vec<Device>) {
        let (_, mut p, _) = super::super::tests::fixture();
        p.worker_memory_mib = 768;
        p.workspace_mib_per_device = 256;
        p.native_vram_reserve_mib = 1024;
        p.context = 65536;
        p.parallel = 1;
        let layers: Vec<u64> = (0..40)
            .map(|n| {
                if !(5..35).contains(&n) || n >= 7 && (n - 7) % 3 == 0 {
                    126697472
                } else {
                    112099328
                }
            })
            .collect();
        let g = Geometry {
            context: 131072,
            file_type: 15,
            architecture: "granite".into(),
            shared_weights: 568410112,
            input_weights: 231211008,
            output_weights: 337199104,
            unplaced_weights: 0,
            layer_largest_tensor: vec![43008000; 40],
            output_largest_tensor: 337182720,
            layer_weights: layers,
            kv_widths: vec![2048; 40],
            kv_key_widths: vec![1024; 40],
            kv_value_widths: vec![1024; 40],
        };
        let cpu = Contract {
            schema: 2,
            unit: "llama-rpc-server.service".into(),
            executable: "/usr/libexec/mios/llamacpp-native/ggml-rpc-server".into(),
            executable_sha256: "a".repeat(64),
            host_memory_max_bytes: 768 * MIB,
            host_reserve_bytes: p.host_reserve_mib * MIB,
            host_workspace_bytes: 256 * MIB,
            tensor_cache: true,
            split_weight: 1,
            local_rpc: false,
            backend: Backend::Cpu {},
        };
        let gpu = Contract {
            schema: 2,
            unit: "mios-native-cuda-rpc.service".into(),
            executable: "/usr/libexec/mios/llamacpp-cuda713-rpc/ggml-rpc-server".into(),
            executable_sha256: "b".repeat(64),
            host_memory_max_bytes: 2048 * MIB,
            host_reserve_bytes: p.host_reserve_mib * MIB,
            host_workspace_bytes: 1024 * MIB,
            tensor_cache: false,
            split_weight: 40,
            local_rpc: true,
            backend: Backend::Cuda {
                image: format!("ghcr.io/ggml-org/llama.cpp@sha256:{}", "c".repeat(64)),
                image_id: "d".repeat(64),
                container: "mios-native-cuda-rpc".into(),
                plugin: "/usr/libexec/mios/llamacpp-cuda713-rpc/libggml-rpc.so".into(),
                plugin_sha256: "e".repeat(64),
                abi_receipt: "/var/lib/mios/distributed-inference/cuda-abi.json".into(),
                abi_receipt_sha256: "f".repeat(64),
                backend_api_version: 3,
                device_uuid: "GPU-2cc370a7-c701-73ed-483e-1c0ae56d3210".into(),
                driver_version: "620.73.04".into(),
                vram_max_bytes: 11776 * MIB,
                vram_reserve_bytes: 1024 * MIB,
                vram_workspace_bytes: 1536 * MIB,
            },
        };
        let devices = vec![
            Device {
                machine: "1".repeat(32),
                endpoint: "100.64.0.2:8550".parse().unwrap(),
                device: "RPC0".into(),
                source_commit: p.source_commit.clone(),
                available_bytes: (p.host_reserve_mib + 768) * MIB,
                admitted_bytes: 768 * MIB,
                backend: "cpu".into(),
                session_id: "1".repeat(64),
                session_started_unix_s: now(),
                contract: Some(cpu),
                observation: Some(Observation {
                    host_available_bytes: (p.host_reserve_mib + 768) * MIB,
                    host_owned_bytes: 0,
                    native_free_vram_bytes: None,
                    nvml_free_vram_bytes: None,
                    owned_vram_bytes: None,
                }),
            },
            Device {
                machine: "2".repeat(32),
                endpoint: "127.0.0.1:8550".parse().unwrap(),
                device: "RPC1".into(),
                source_commit: p.source_commit.clone(),
                available_bytes: 12800 * MIB,
                admitted_bytes: 11776 * MIB,
                backend: "cuda".into(),
                session_id: "2".repeat(64),
                session_started_unix_s: now(),
                contract: Some(gpu),
                observation: Some(Observation {
                    host_available_bytes: (p.host_reserve_mib + 2048) * MIB,
                    host_owned_bytes: 0,
                    native_free_vram_bytes: Some(12800 * MIB),
                    nvml_free_vram_bytes: Some(12989 * MIB),
                    owned_vram_bytes: Some(0),
                }),
            },
        ];
        (p, g, devices)
    }
    #[test]
    fn native_memory_probe_requires_exact_rpc_endpoint_device_and_valid_free_total() {
        let endpoint = "127.0.0.1:8550".parse().unwrap();
        assert_eq!(
            native_rpc_memory(
                "Available devices:\n  RPC0: 127.0.0.1:8550 (24131 MiB, 12800 MiB free)\n",
                endpoint
            )
            .unwrap(),
            12800 * MIB
        );
        for text in [
            "CUDA0: GPU (24564 MiB, 12800 MiB free)",
            "RPC0: 100.64.0.2:8550 (24564 MiB, 12800 MiB free)",
            "RPC0: 127.0.0.1:8550 (1 MiB, 12800 MiB free)",
            "RPC0: 127.0.0.1:8550 (24131 MiB, 12800 MiB free)\nRPC1: foreign",
        ] {
            assert!(native_rpc_memory(text, endpoint).is_err());
        }
    }
    #[test]
    fn granite_exact_whole_layer_split_respects_separate_cpu_and_cuda_budgets() {
        let (p, g, d) = fixture();
        let usage = reservations(&g, &d, &p).unwrap();
        assert_eq!(usage[0], 790265856); // 753.65625MiB, CPU block0 + two weight copies +F16 KV bound.
        assert_eq!(usage[1], 12158697472); // 11595.4375MiB, blocks1..39/output +q8 KV +CUDA workspace.
    }
    #[test]
    fn two_actual_context_slots_cannot_reuse_single_slot_ram_and_vram_reservations() {
        let (mut p, g, d) = fixture();
        p.parallel = 2;
        assert!(reservations(&g, &d, &p).unwrap_err().contains("CPU layers"));
    }
    #[test]
    fn one_more_cpu_layer_is_rejected_instead_of_averaging_model_size() {
        let (p, g, mut d) = fixture();
        d[0].contract.as_mut().unwrap().split_weight = 2;
        d[1].contract.as_mut().unwrap().split_weight = 39;
        assert!(reservations(&g, &d, &p).unwrap_err().contains("CPU layers"));
    }
    #[test]
    fn native_cuda_free_memory_is_independent_of_driver_free_memory() {
        let (p, _, mut d) = fixture();
        d[1].observation.as_mut().unwrap().native_free_vram_bytes = Some(12799 * MIB);
        d[1].available_bytes = 12799 * MIB;
        assert!(d[1]
            .contract
            .as_ref()
            .unwrap()
            .admit(&d[1], &p)
            .unwrap_err()
            .contains("VRAM"));
    }
    #[test]
    fn existing_owned_gpu_memory_can_be_readmitted_without_borrowing_foreign_allocations() {
        let (p, _, mut d) = fixture();
        let o = d[1].observation.as_mut().unwrap();
        o.native_free_vram_bytes = Some(2800 * MIB);
        o.nvml_free_vram_bytes = Some(2800 * MIB);
        o.owned_vram_bytes = Some(10000 * MIB);
        d[1].contract.as_ref().unwrap().admit(&d[1], &p).unwrap();
        d[1].observation.as_mut().unwrap().owned_vram_bytes = Some(9999 * MIB);
        d[1].available_bytes -= MIB;
        assert!(d[1].contract.as_ref().unwrap().admit(&d[1], &p).is_err());
    }
    #[test]
    fn gpu_vram_cannot_substitute_for_host_ram_or_erase_a_live_reserve_breach() {
        let (p, _, mut d) = fixture();
        d[1].observation.as_mut().unwrap().host_available_bytes = (p.host_reserve_mib - 1) * MIB;
        assert!(d[1]
            .contract
            .as_ref()
            .unwrap()
            .admit(&d[1], &p)
            .unwrap_err()
            .contains("host RAM"));
        let (p, _, mut d) = fixture();
        let o = d[1].observation.as_mut().unwrap();
        o.native_free_vram_bytes = Some(1023 * MIB);
        o.owned_vram_bytes = Some(11776 * MIB);
        d[1].available_bytes = (1023 + 11776) * MIB;
        assert!(d[1]
            .contract
            .as_ref()
            .unwrap()
            .admit(&d[1], &p)
            .unwrap_err()
            .contains("VRAM"));
    }
    #[test]
    fn missing_native_memory_or_backend_artifact_facts_fail_closed() {
        let (p, _, mut d) = fixture();
        d[1].observation.as_mut().unwrap().native_free_vram_bytes = None;
        assert!(d[1].contract.as_ref().unwrap().admit(&d[1], &p).is_err());
        d[1].backend = "vulkan".into();
        assert!(d[1]
            .contract
            .as_ref()
            .unwrap()
            .admit(&d[1], &p)
            .unwrap_err()
            .contains("backend"));
    }
    #[test]
    fn cuda_contract_rejects_floating_images_wrong_api_and_tensor_file_cache() {
        let (p, _, mut d) = fixture();
        let c = d[1].contract.as_mut().unwrap();
        c.tensor_cache = true;
        assert!(c.validate(&p).is_err());
        c.tensor_cache = false;
        let Backend::Cuda { image, .. } = &mut c.backend else {
            unreachable!()
        };
        *image = "ghcr.io/ggml-org/llama.cpp:server-cuda".into();
        assert!(c.validate(&p).is_err());
        let (p, _, mut d) = fixture();
        let c = d[1].contract.as_mut().unwrap();
        let Backend::Cuda {
            backend_api_version,
            ..
        } = &mut c.backend
        else {
            unreachable!()
        };
        *backend_api_version = 2;
        assert!(c.validate(&p).is_err());
    }
    #[test]
    fn unsupported_shared_or_tied_tensor_placement_is_rejected() {
        let (p, mut g, d) = fixture();
        g.unplaced_weights = 32;
        assert!(reservations(&g, &d, &p).unwrap_err().contains("geometry"));
        g.unplaced_weights = 0;
        g.output_weights = 0;
        assert!(reservations(&g, &d, &p).is_err());
    }
    #[test]
    fn backend_identity_requires_actual_kernel_and_container_session() {
        let (_, _, d) = fixture();
        let c = d[1].contract.as_ref().unwrap();
        let mut s = RuntimeSession {
            unit_invocation: "a".repeat(32),
            network_namespace: 42,
            container_id: Some("b".repeat(64)),
        };
        validate_runtime(Some(&s), Some(c)).unwrap();
        s.container_id = None;
        assert!(validate_runtime(Some(&s), Some(c)).is_err());
        assert!(validate_runtime(None, Some(c)).is_err());
        assert!(validate_runtime(Some(&s), None).is_err());
        validate_runtime(None, None).unwrap();
    }
    #[test]
    fn unsupported_backend_and_extra_artifact_fields_are_not_silently_ignored() {
        assert!(serde_json::from_value::<Backend>(json!({"kind":"vulkan"})).is_err());
        assert!(
            serde_json::from_value::<Backend>(json!({"kind":"cpu","plugin":"foreign.so"})).is_err()
        );
    }
}
