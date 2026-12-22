// AI-hint: Picks the endpoint and model that answer a request: a graphics card with a proven engine, else the light lane or the processor.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/lanes_resolver.py, src/mios-rs/mios-agent-pipe/src/routing/lanes.rs
use super::lanes::{serves_model, Lane, LaneResolver, HEAVY};
use crate::{
    access::authn,
    app::{App, Part},
    http,
    kernel::config::{self, Config},
    native_sharing, py,
    scheduler::blades,
    server::enrich::is_remote_endpoint,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// The arbiter's state in which this machine's card serves models.
const AI_EXCLUSIVE: &str = "AI_EXCLUSIVE";
const MAX_RECEIPT_BYTES: u64 = 65536;

/// Which models the light proxy only passes on to the processor lane.
struct CpuProxy {
    at: Instant,
    endpoint: String,
    peer_models: HashSet<String>,
    local_models: HashSet<String>,
    cpu_up: Option<bool>,
}

#[derive(Default)]
pub struct LaneState {
    resolver: Mutex<Option<Arc<LaneResolver>>>,
    gpu_state: Mutex<Option<(Instant, String)>>,
    heavy_probe: Mutex<Option<(Instant, bool)>>,
    /// The last logged verdict on the heavy lane's engine.
    primary_status: Mutex<Option<String>>,
    /// Lane address -> the context its engine was started with.
    contexts: Mutex<HashMap<String, Option<i64>>>,
    cpu_proxy: Mutex<Option<CpuProxy>>,
}

impl Part for LaneState {
    fn build(_: &App) -> Self {
        LaneState::default()
    }
}

fn held<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Request headers for this destination only, with its own credential; never reuse them for another endpoint.
pub fn inference_headers(app: &Arc<App>, endpoint: &str) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_owned(), "application/json".to_owned())];
    authn::apply_outbound_auth(app, &mut headers, endpoint);
    headers
}

/// The status and body of a GET that carries the credential of `lane`.
async fn fetch(
    app: &Arc<App>,
    lane: &str,
    url: String,
    seconds: f64,
) -> Result<(u16, Vec<u8>), http::Error> {
    let reply = http::get(url)
        .headers(inference_headers(app, lane))
        .timeout(seconds)
        .send()
        .await?;
    Ok((reply.status, reply.bytes().await?))
}

fn json_of(body: &[u8]) -> Value {
    serde_json::from_slice(body).unwrap_or_default()
}

/// What the arbiter says about this machine's card: AI_EXCLUSIVE, DRAINING_SLEEP, VM_ATTACHED or RESTORING_AI. Kept
/// for 50 ms, so that a burst of requests does not read the file each time.
fn gpu_arbiter_state(app: &Arc<App>) -> String {
    if let Some(state) = config::env_set(app, "MIOS_GPU_STATE") {
        return state.trim().to_owned();
    }
    let part = app.part::<LaneState>();
    let mut kept = held(&part.gpu_state);
    if let Some((at, state)) = kept.as_ref() {
        if at.elapsed() < Duration::from_millis(50) {
            return state.clone();
        }
    }
    let state = [
        config::env_str(app, "MIOS_GPU_STATE_FILE", "/run/mios/gpu-state"),
        "/run/mios-gpu-state".into(),
        "/var/run/mios/gpu-state".into(),
    ]
    .iter()
    .filter_map(|path| std::fs::read_to_string(path).ok())
    .map(|text| text.trim().to_owned())
    .find(|text| !text.is_empty())
    .unwrap_or_else(|| AI_EXCLUSIVE.into());
    *kept = Some((Instant::now(), state.clone()));
    state
}

struct EnginePolicy {
    /// `[ai.engine_policy]`
    table: Value,
    selector: String,
    /// Why this machine's heavy lane may not lead.
    refused: Option<&'static str>,
}

fn engine_policy(app: &Arc<App>) -> EnginePolicy {
    let ai = config::toml_section(app, "ai");
    let table = &ai["engine_policy"];
    if py::truthy(table) && !table.is_object() {
        return EnginePolicy {
            table: json!({}),
            selector: String::new(),
            refused: Some("invalid engine policy"),
        };
    }
    let selector = config::env_set(app, "MIOS_AGENT_PIPE_HEAVY_ENGINE")
        .or_else(|| Some(py::str_or_empty(&ai["heavy_engine"])).filter(|own| !own.is_empty()))
        .map_or_else(|| "auto".into(), |own| own.trim().to_lowercase());
    let primary = py::str_or_empty(&table["primary"]).to_lowercase();
    let refused = if !matches!(primary.as_str(), "" | "llamacpp") {
        Some("primary engine policy requires llama.cpp")
    } else {
        match selector.as_str() {
            "light" => Some("light-only route explicitly selected"),
            "auto" | "llamacpp" | "llamacpp-vulkan" => None,
            _ => Some("deprecated or unsupported primary selector; migrate to auto/llamacpp"),
        }
    };
    EnginePolicy {
        table: table.clone(),
        selector,
        refused,
    }
}

/// The producer's receipt: a regular file of at most 64 KiB that only root can have written.
fn read_receipt(path: &Path) -> Result<Value, &'static str> {
    const UNREADABLE: &str = "primary runtime receipt unavailable";
    let parent = path
        .parent()
        .filter(|_| path.is_absolute())
        .ok_or("invalid primary receipt path")?;
    let folder = std::fs::metadata(parent).map_err(|_| UNREADABLE)?;
    if folder.uid() != 0 || folder.mode() & 0o022 != 0 {
        return Err("untrusted primary receipt directory");
    }
    let source = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| UNREADABLE)?;
    let info = source.metadata().map_err(|_| UNREADABLE)?;
    if !info.is_file() || info.uid() != 0 || info.mode() & 0o022 != 0 {
        return Err("untrusted primary receipt ownership/type/mode");
    }
    let mut data = Vec::new();
    source
        .take(MAX_RECEIPT_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|_| UNREADABLE)?;
    if data.len() as u64 > MAX_RECEIPT_BYTES {
        return Err("oversized primary receipt");
    }
    serde_json::from_slice(&data)
        .ok()
        .filter(Value::is_object)
        .ok_or("invalid primary receipt object")
}

/// Ok when a machine's own runtime evidence binds this lane to a running native engine on a graphics card.
fn check_receipt(
    payload: &Value,
    endpoint: &str,
    model: &str,
    policy: &EnginePolicy,
    selector: &str,
) -> Result<(), &'static str> {
    let positive = |key: &str| payload[key].as_u64().is_some_and(|n| n > 0);
    let digest = |key: &str, len: usize| {
        payload[key]
            .as_str()
            .is_some_and(|hex| hex.len() == len && hex.bytes().all(|c| c.is_ascii_hexdigit()))
    };
    if payload["schema"].as_i64() != Some(1) || payload["engine"] != "llamacpp" {
        return Err("primary receipt does not prove llama.cpp");
    }
    if payload["backend"] != "cuda" && payload["backend"] != "vulkan" {
        return Err("primary receipt has no supported native GPU backend");
    }
    if selector == "llamacpp-vulkan" && payload["backend"] != "vulkan" {
        return Err("primary receipt does not prove the selected Vulkan backend");
    }
    if !positive("native_gpu_layers") || !positive("native_gpu_buffer_bytes") {
        return Err("primary receipt does not prove actual GPU offload");
    }
    if ["container_id", "image_id", "actual_native_device"]
        .iter()
        .any(|key| payload[*key].as_str().is_none_or(|id| id.trim().is_empty()))
    {
        return Err("primary receipt is missing runtime identity");
    }
    if !positive("process_id") {
        return Err("primary receipt has no verified process");
    }
    if !digest("executable_sha256", 64) {
        return Err("primary receipt has no native executable digest");
    }
    if !digest("source_commit", 40) {
        return Err("primary receipt has no native source identity");
    }
    let aliases = match payload.get("endpoint_aliases") {
        None => &[][..],
        Some(Value::Array(rows)) if rows.iter().all(Value::is_string) => rows,
        Some(_) => return Err("primary receipt has invalid endpoint aliases"),
    };
    let endpoints: Vec<&str> = std::iter::once(&payload["endpoint"])
        .chain(aliases)
        .map(|item| item.as_str().unwrap_or_default())
        .collect();
    let concrete = |url: &str| {
        (url.starts_with("http://") || url.starts_with("https://")) && !url.contains("${")
    };
    let wanted = endpoint.trim_end_matches('/');
    if !endpoints.iter().all(|url| concrete(url))
        || !endpoints
            .iter()
            .any(|url| url.trim_end_matches('/') == wanted)
        || payload["model"] != model
    {
        return Err("primary receipt does not bind this endpoint/model");
    }
    let max_age = policy
        .table
        .get("primary_receipt_max_age_s")
        .map_or(Some(120.0), Value::as_f64);
    let (Some(captured), Some(expires), Some(max_age)) = (
        payload["captured_unix_s"].as_f64(),
        payload["expires_unix_s"].as_f64(),
        max_age.filter(|age| age.is_finite()),
    ) else {
        return Err("primary receipt has invalid freshness bounds");
    };
    let now = py::now();
    let fresh = max_age > 0.0
        && captured <= now
        && now < expires
        && now - captured <= max_age
        && expires - captured <= max_age;
    if !fresh {
        return Err("primary receipt is stale or future-dated");
    }
    Ok(())
}

/// True when this machine's heavy lane runs the native engine by its own fresh receipt, which `/models` cannot prove.
fn primary_heavy_verified(app: &Arc<App>) -> bool {
    let settings = app.part::<Config>();
    let policy = engine_policy(app);
    let proof = match policy.refused {
        Some(reason) => Err(reason),
        None => {
            let path = match policy.table.get("primary_receipt_file") {
                None => "/run/mios/inference/primary-heavy.json",
                Some(own) => own.as_str().unwrap_or_default(),
            };
            read_receipt(Path::new(path)).and_then(|payload| {
                check_receipt(
                    &payload,
                    &settings.tool_backend_heavy,
                    &settings.tool_backend_heavy_model,
                    &policy,
                    &policy.selector,
                )
            })
        }
    };
    let verified = proof.is_ok();
    let status = proof.err().unwrap_or("verified native llama.cpp primary");
    let part = app.part::<LaneState>();
    let mut last = held(&part.primary_status);
    if last.as_deref() != Some(status) {
        *last = Some(status.into());
        if verified {
            crate::info!("primary engine: {status}");
        } else {
            crate::warning!("primary heavy unavailable: {status}; retaining light lane");
        }
    }
    verified
}

/// Whether the heavy lane serves its model now, asked at most once per probe interval.
async fn heavy_lane_up(app: &Arc<App>) -> bool {
    if !primary_heavy_verified(app) || gpu_arbiter_state(app) != AI_EXCLUSIVE {
        return false;
    }
    let settings = app.part::<Config>();
    let part = app.part::<LaneState>();
    let now = Instant::now();
    if let Some((at, ok)) = *held(&part.heavy_probe) {
        if (now - at).as_secs_f64() < settings.heavy_probe_ttl {
            return ok;
        }
    }
    let heavy = &settings.tool_backend_heavy;
    let ok = fetch(app, heavy, format!("{heavy}/models"), 2.0)
        .await
        .is_ok_and(|(status, body)| {
            serves_model(status, &json_of(&body), &settings.tool_backend_heavy_model)
        });
    *held(&part.heavy_probe) = Some((now, ok));
    ok
}

/// The lane serves this model; its answer also says how much text it can read.
async fn serves(app: &Arc<App>, url: &str, model: &str) -> Result<bool, http::Error> {
    let (status, body) = fetch(app, url, format!("{url}/models"), 2.0).await?;
    let payload = json_of(&body);
    if !serves_model(status, &payload, model) {
        return Ok(false);
    }
    let context = payload["data"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == model))
        .and_then(|row| row["meta"]["n_ctx"].as_i64());
    held(&app.part::<LaneState>().contexts).insert(url.trim_end_matches('/').to_owned(), context);
    Ok(true)
}

/// A card's memory in MB, 0 when it is not given.
fn memory_mb(value: &Value) -> Result<f64, String> {
    if !py::truthy(value) {
        return Ok(0.0);
    }
    value
        .as_f64()
        .ok_or_else(|| "vram_budget_mb is not a number".into())
}

/// The graphics cards of the other machines in `[nodes.*]`, each with its memory.
fn peer_lanes(app: &Arc<App>) -> Result<Vec<(f64, Lane)>, String> {
    let blades = config::toml_section(app, "blades");
    let nodes = config::toml_section(app, "nodes");
    nodes
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, node)| {
            node["lane"] == "gpu"
                && node["enabled"] != false
                && py::truthy(&node["model"])
                && node["endpoint"].as_str().is_some_and(is_remote_endpoint)
        })
        .map(|(name, node)| {
            let blade = py::str_or_empty(&node["blade"]);
            let url = py::str(&node["endpoint"]);
            let lane = Lane::new(
                format!("node:{name}"),
                url.trim_end_matches('/'),
                py::str(&node["model"]),
            );
            Ok((memory_mb(&blades[&blade]["vram_budget_mb"])?, lane))
        })
        .collect()
}

/// A lane's address, taken apart.
struct Address {
    /// `scheme://host:port`, as it is written.
    origin: String,
    host: String,
    port: String,
    path: String,
}

impl Address {
    fn of(url: &str) -> Option<Address> {
        let (scheme, rest) = url.split_once("://")?;
        let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
        let (netloc, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        let place = netloc.rsplit('@').next()?;
        let (host, port) = place.rsplit_once(':')?;
        let host = host.trim_matches(['[', ']']).to_lowercase();
        if host.is_empty() || port.parse::<u16>().is_err() {
            return None;
        }
        Some(Address {
            origin: format!("{scheme}://{netloc}"),
            host,
            port: port.into(),
            path: path.into(),
        })
    }
}

/// The receipt in a peer's envelope. Only the SSH host key that an administrator of this machine pinned for that
/// address can have signed it, so nobody on the way can make one up.
async fn signed_by(host: &str, pinned: &str, envelope: &Value) -> Result<Value, String> {
    let keys: String = pinned
        .lines()
        .filter_map(|line| line.trim().split_once(' '))
        .filter(|(names, _)| names.split(',').any(|name| name == host))
        .map(|(_, key)| format!("peer {key}\n"))
        .collect();
    if keys.is_empty() {
        return Err("no pinned host key for this peer".into());
    }
    let (Some(payload), Some(signature)) =
        (envelope["payload"].as_str(), envelope["signature"].as_str())
    else {
        return Err("the peer's receipt is not signed".into());
    };
    let folder = tempfile::Builder::new()
        .prefix("mios-peer-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let put = |name: &str, text: &str| -> Result<PathBuf, String> {
        let path = folder.path().join(name);
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        Ok(path)
    };
    let (allowed, signed) = (put("allowed", &keys)?, put("signature", signature)?);
    let message = std::fs::File::open(put("payload", payload)?).map_err(|e| e.to_string())?;
    let mut verifier = tokio::process::Command::new("ssh-keygen")
        .args(["-Y", "verify", "-I", "peer", "-n"])
        .arg("mios-primary-inference-v1")
        .arg("-f")
        .arg(&allowed)
        .arg("-s")
        .arg(&signed)
        .stdin(message)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("ssh-keygen: {e}"))?;
    match tokio::time::timeout(Duration::from_secs(5), verifier.wait()).await {
        Ok(Ok(done)) if done.success() => {
            serde_json::from_str(payload).map_err(|_| "the peer's receipt is not JSON".into())
        }
        Ok(_) => Err("the peer's signature does not verify".into()),
        Err(_) => {
            // Reaped here; on cancellation the runtime reaps what kill_on_drop stops.
            let _ = verifier.kill().await;
            Err("the peer's signature took too long to verify".into())
        }
    }
}

/// A peer's lane counts only with its own signed receipt of the engine that runs there. The lane itself delivers it,
/// so this needs no port that the lane does not already use.
async fn peer_ready(app: &Arc<App>, lane: &Lane) -> bool {
    let ready = async {
        let at = Address::of(&lane.url).ok_or("its address names no port")?;
        let reply = http::get(format!("{}/primary.json", at.origin))
            .headers(inference_headers(app, &lane.url))
            .timeout(2.0)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if reply.status != 200 {
            return Err("the peer delivers no receipt".to_owned());
        }
        let body = reply
            .bytes_limited(native_sharing::MAX_CARRIER_BYTES)
            .await
            .map_err(|_| "the peer delivers no receipt")?;
        let hosts = PathBuf::from(py::str_or_empty(
            &native_sharing::config(app)["ssh_known_hosts"],
        ));
        let pinned = tokio::task::spawn_blocking(move || native_sharing::protected(&hosts))
            .await
            .map_err(|e| e.to_string())??;
        let pinned = String::from_utf8(pinned).map_err(|e| e.to_string())?;
        let receipt = signed_by(&at.host, &pinned, &json_of(&body)).await?;
        // The receipt names the engine's own loopback address; the pinned key binds the machine.
        let own = format!("http://127.0.0.1:{}{}", at.port, at.path);
        check_receipt(&receipt, &own, &lane.model, &engine_policy(app), "auto")?;
        serves(app, &lane.url, &lane.model)
            .await
            .map_err(|e| e.to_string())
    };
    match ready.await {
        Ok(ready) => ready,
        Err(why) => {
            crate::info!("{} cannot lead: {why}", lane.id);
            false
        }
    }
}

/// True when every slot of the lane already answers somebody.
async fn busy(app: &Arc<App>, lane: &Lane) -> bool {
    let base = lane.url.strip_suffix("/v1").unwrap_or(&lane.url);
    fetch(
        app,
        &lane.url,
        format!("{base}/slots?fail_on_no_slot=1"),
        1.0,
    )
    .await
    .is_ok_and(|(status, _)| status == 503)
}

/// An address that `peers` holds needs that peer's own proof, whichever lane names it.
async fn probe(app: &Arc<App>, lane: &Lane, peers: &[Lane]) -> bool {
    let peer = peers
        .iter()
        .find(|peer| peer.id == lane.id)
        .or_else(|| peers.iter().rfind(|peer| peer.url == lane.url));
    if let Some(peer) = peer {
        return peer_ready(app, peer).await;
    }
    let settings = app.part::<Config>();
    if lane.url.trim_end_matches('/') == settings.tool_backend_heavy {
        return primary_heavy_verified(app)
            && gpu_arbiter_state(app) == AI_EXCLUSIVE
            && serves(app, &lane.url, &settings.tool_backend_heavy_model)
                .await
                .unwrap_or(false);
    }
    fetch(app, &lane.url, format!("{}/models", lane.url), 2.0)
        .await
        .is_ok_and(|(status, _)| status == 200)
}

/// The one resolver, made from the configuration on the first call. Err when that does not read.
fn lane_resolver(app: &Arc<App>) -> Result<Arc<LaneResolver>, String> {
    let part = app.part::<LaneState>();
    let mut kept = held(&part.resolver);
    if let Some(resolver) = kept.as_ref() {
        return Ok(resolver.clone());
    }
    let settings = app.part::<Config>();
    let policy = engine_policy(app);
    if let Some(reason) = policy.refused {
        crate::warning!(
            "primary heavy disabled: {reason}; profile value preserved ({})",
            policy.selector
        );
    }
    if policy.table["supplementary"] == "sglang" {
        crate::warning!(
            "supplementary engine unavailable: fresh compatible local GPU proof and a separate endpoint are required"
        );
    }
    let cpu_port = config::env_str(app, "MIOS_PORTS_CPU_NODE", "8510");
    let heavy = Lane::new(
        HEAVY,
        &settings.tool_backend_heavy,
        &settings.tool_backend_heavy_model,
    );
    let mut lanes = vec![
        Lane::new(
            "light",
            &settings.tool_backend,
            &settings.tool_backend_model,
        ),
        Lane::new(
            "cpu_node",
            format!("http://localhost:{cpu_port}/v1"),
            &settings.tool_backend_model,
        ),
        heavy.clone(),
    ];
    let mut cards = Vec::new();
    if policy.refused.is_none() {
        let blades = config::toml_section(app, "blades");
        let memory = match blades[&blades::local_blade_name(app)].get("vram_budget_mb") {
            Some(own) => memory_mb(own)?,
            None => memory_mb(&config::toml_section(app, "dispatch")["vram_budget_mb"])?,
        };
        cards.push((memory, heavy));
    }
    let peers = peer_lanes(app)?;
    let peer_lanes: Arc<[Lane]> = peers.iter().map(|(_, lane)| lane.clone()).collect();
    lanes.extend(peer_lanes.iter().cloned());
    cards.extend(peers);
    // The largest card first, wherever it is; this machine's own one when they are equal.
    cards.sort_by(|a, b| b.0.total_cmp(&a.0));
    let chain: Vec<String> = cards
        .into_iter()
        .map(|(_, lane)| lane.id)
        .chain(["light".into()])
        .collect();
    let escalation = py::str(&config::toml_section(app, "ai")["remote_escalation"]);
    if config::is_on(&escalation) || escalation.trim().eq_ignore_ascii_case("enforce") {
        crate::warning!(
            "remote primary escalation unavailable: independently verified peer engine receipts required"
        );
    }
    let cooldown = config::env_str(app, "MIOS_AGENT_PIPE_LANE_COOLDOWN", "60");
    let cooldown = py::float(&Value::String(cooldown))
        .ok_or("MIOS_AGENT_PIPE_LANE_COOLDOWN is not a number")?;
    crate::info!(
        "lane resolver: heavy_engine={} chain={}",
        policy.selector,
        py::repr(&json!(chain))
    );
    let resolver = Arc::new(LaneResolver::new(
        lanes,
        vec![("heavy".into(), chain.clone()), ("tool".into(), chain)],
        Box::new(move |app, lane| {
            let peers = peer_lanes.clone();
            Box::pin(async move { probe(&app, &lane, &peers).await })
        }),
        Some(Box::new(|app, lane| {
            Box::pin(async move { busy(&app, &lane).await })
        })),
        settings.heavy_probe_ttl,
        cooldown,
    ));
    *kept = Some(resolver.clone());
    Ok(resolver)
}

/// An endpoint without its `/v1` and `/chat/completions`.
fn base(endpoint: &str) -> &str {
    let bare = endpoint.trim_end_matches('/');
    let bare = bare.strip_suffix("/chat/completions").unwrap_or(bare);
    let bare = bare.trim_end_matches('/');
    bare.strip_suffix("/v1").unwrap_or(bare)
}

/// A processor, or a card whose whole context the full set of tools would nearly fill.
pub fn is_compact_lane(app: &Arc<App>, endpoint: &str) -> bool {
    if is_cpu_node_endpoint(app, endpoint) {
        return true;
    }
    let size = held(&app.part::<LaneState>().contexts)
        .get(endpoint.trim_end_matches('/'))
        .copied()
        .flatten();
    let limit = py::int(&config::toml_section(app, "dispatch")["compact_context"]).unwrap_or(0);
    size.is_some_and(|size| size != 0 && size <= limit)
}

/// The processor lane's /v1 base, or "" when it has no port.
pub fn cpu_node_base(app: &Arc<App>) -> String {
    let port = config::env_set(app, "MIOS_PORTS_CPU_NODE")
        .unwrap_or_else(|| py::str_or_empty(&config::toml_section(app, "ports")["cpu_node"]));
    match port.trim() {
        "" => String::new(),
        port => format!("http://localhost:{port}/v1"),
    }
}

pub fn is_cpu_node_endpoint(app: &Arc<App>, endpoint: &str) -> bool {
    let own = cpu_node_base(app);
    !own.is_empty() && base(endpoint.trim()) == base(&own)
}

/// True when `endpoint` is the light proxy and only the running processor lane behind it serves `model`.
pub fn should_bypass_light_cpu_proxy<'a>(
    app: &'a Arc<App>,
    endpoint: &'a str,
    model: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move {
        let direct = config::env_str(app, "MIOS_AGENT_PIPE_DIRECT_CPU_PROXY", "1");
        if matches!(
            direct.trim().to_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ) || model.trim().is_empty()
        {
            return false;
        }
        let settings = app.part::<Config>();
        let light = settings.light_base.trim_end_matches('/');
        let cpu = cpu_node_base(app);
        let asked = base(endpoint.trim());
        if asked.is_empty() || asked != light || cpu.is_empty() {
            return false;
        }
        let part = app.part::<LaneState>();
        if let Some(kept) = held(&part.cpu_proxy)
            .as_ref()
            .filter(|kept| kept.endpoint == asked && kept.at.elapsed() < Duration::from_secs(30))
        {
            if !kept.only_the_peer_serves(model) {
                return false;
            }
            if let Some(up) = kept.cpu_up {
                return up;
            }
        }
        let mut fresh = CpuProxy::new(asked);
        // Any failure below keeps the configured lane.
        if let Ok((200, body)) = fetch(app, light, format!("{light}/v1/models"), 1.5).await {
            fresh.read(&json_of(&body));
            if fresh.only_the_peer_serves(model) {
                fresh.cpu_up = fetch(app, &cpu, format!("{cpu}/models"), 1.5)
                    .await
                    .ok()
                    .map(|(status, _)| status == 200);
            }
        }
        let up = fresh.cpu_up == Some(true);
        *held(&part.cpu_proxy) = Some(fresh);
        up
    })
}

impl CpuProxy {
    fn new(endpoint: &str) -> CpuProxy {
        CpuProxy {
            at: Instant::now(),
            endpoint: endpoint.into(),
            peer_models: HashSet::new(),
            local_models: HashSet::new(),
            cpu_up: None,
        }
    }

    fn only_the_peer_serves(&self, model: &str) -> bool {
        self.peer_models.contains(model) && !self.local_models.contains(model)
    }

    /// Sort the proxy's own model list into its peer's models and those it runs itself.
    fn read(&mut self, listing: &Value) {
        for item in listing["data"].as_array().into_iter().flatten() {
            let id = py::str_or_empty(&item["id"]);
            let origin = &item["meta"]["llamaswap"];
            if origin["type"] != "peer" {
                let aliases = origin["aliases"].as_array().into_iter().flatten();
                self.local_models
                    .extend(aliases.filter_map(Value::as_str).map(str::to_owned));
                self.local_models.insert(id);
            } else if origin["peerID"] == "cpu-node" {
                if let Some((_, name)) = id.split_once('/') {
                    self.peer_models.insert(name.to_owned());
                }
                self.peer_models.insert(id);
            }
        }
    }
}

/// The processor lane itself when the light proxy would only pass this model on to it, else the lane as given.
async fn past_light_proxy(app: &Arc<App>, lane: (String, String)) -> (String, String) {
    if should_bypass_light_cpu_proxy(app, &lane.0, &lane.1).await {
        return (cpu_node_base(app), lane.1);
    }
    lane
}

/// `[llamacpp.distributed].model_name` is the model that the shared native pool serves.
fn is_shared_model(app: &Arc<App>, model: &str) -> bool {
    config::toml_section(app, "llamacpp.distributed")["model_name"] == model
}

async fn shared_pool(app: &Arc<App>) -> Result<(String, String), String> {
    native_sharing::selected(app)
        .await
        .and_then(|lane| lane.ok_or(native_sharing::NativePoolUnavailable))
        .map_err(|e| e.to_string())
}

/// (url, model) for the tool loop. Err only when the shared native pool is the primary and has no current lease
/// (Python's NativePoolUnavailable).
pub fn pick_tool_backend<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move {
        if native_sharing::primary_enabled(app) {
            return shared_pool(app).await;
        }
        let settings = app.part::<Config>();
        let light = (
            settings.tool_backend.clone(),
            settings.tool_backend_model.clone(),
        );
        let state = gpu_arbiter_state(app);
        if state != AI_EXCLUSIVE && peer_lanes(app).map_or(true, |peers| peers.is_empty()) {
            crate::info!(
                "GPU arbiter in state {state}: routing to the light or processor lane ({})",
                light.0
            );
            return Ok(past_light_proxy(app, light).await);
        }
        if let Ok(resolver) = lane_resolver(app) {
            if !primary_heavy_verified(app) {
                // Kept health must not outlive the native proof.
                resolver.mark_down(HEAVY);
            }
            if let Some(lane) = resolver.pick(app, "tool").await {
                return Ok(past_light_proxy(app, lane.as_tuple()).await);
            }
        }
        if heavy_lane_up(app).await {
            return Ok((
                settings.tool_backend_heavy.clone(),
                settings.tool_backend_heavy_model.clone(),
            ));
        }
        Ok(past_light_proxy(app, light).await)
    })
}

/// The graphics card that would write the next answer, or None when a processor would.
pub fn leading_card<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Option<(String, String)>> {
    Box::pin(async move {
        let (url, model) = pick_tool_backend(app).await.ok()?;
        let floor = url == app.part::<Config>().tool_backend || is_cpu_node_endpoint(app, &url);
        (!floor).then_some((url, model))
    })
}

/// One ready lane that is not among `attempted`, after an inference request failed.
pub fn pick_tool_backend_alternative<'a>(
    app: &'a Arc<App>,
    attempted: &'a [(String, String)],
) -> BoxFuture<'a, Option<(String, String)>> {
    Box::pin(async move {
        // One physical pool owns its workers: a failed lease never selects a second coordinator.
        if native_sharing::primary_enabled(app)
            || native_sharing::enabled(app)
                && attempted
                    .iter()
                    .any(|(_, model)| is_shared_model(app, model))
        {
            return None;
        }
        match lane_resolver(app) {
            Ok(resolver) => resolver
                .pick_alternative(app, "tool", attempted)
                .await
                .map(|lane| lane.as_tuple()),
            Err(why) => {
                crate::warning!("tool backend alternative selection failed: {why}");
                None
            }
        }
    })
}

/// (endpoint, model) for one stage. The pair stays as given when `explicit_model` is set, when any of the named
/// environment variables is set, or when it is not the default lane and model. Err as in `pick_tool_backend`.
pub fn pick_inference_backend<'a>(
    app: &'a Arc<App>,
    endpoint: &'a str,
    model: &'a str,
    endpoint_env: &'a [&'a str],
    model_env: &'a [&'a str],
    explicit_model: bool,
) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move {
        if native_sharing::enabled(app) && is_shared_model(app, model) {
            return shared_pool(app).await;
        }
        let bare = base(endpoint);
        let url = if bare.is_empty() {
            String::new()
        } else {
            format!("{bare}/v1")
        };
        let original = (url, model.to_owned());
        let named = |key: &&str| !config::env_str(app, key, "").trim().is_empty();
        if explicit_model || endpoint_env.iter().chain(model_env).any(named) {
            return Ok(past_light_proxy(app, original).await);
        }
        let settings = app.part::<Config>();
        if bare != base(&settings.tool_backend)
            || model != settings.tool_backend_model && model != settings.stack_model
        {
            return Ok(original);
        }
        pick_tool_backend(app).await
    })
}

/// (endpoint, model) for the request's own `model` value (Null when absent); the public alias means the default model.
pub fn pick_client_inference_backend<'a>(
    app: &'a Arc<App>,
    requested_model: &'a Value,
) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move {
        let settings = app.part::<Config>();
        let requested = py::str_or_empty(requested_model);
        let explicit = !requested.is_empty() && !config::is_agent_alias(app, &requested);
        pick_inference_backend(
            app,
            &settings.backend,
            if explicit {
                &requested
            } else {
                &settings.backend_model
            },
            &["MIOS_AGENT_PIPE_BACKEND"],
            &["MIOS_AGENT_PIPE_BACKEND_MODEL"],
            explicit,
        )
        .await
    })
}

/// The resolver in use, or None until the first pick.
pub fn lane_resolver_current(app: &Arc<App>) -> Option<Arc<LaneResolver>> {
    held(&app.part::<LaneState>().resolver).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lane's server: replies by path (404 when none is set) and keeps each path with its Authorization.
    #[derive(Clone)]
    struct Node {
        port: u16,
        url: String,
        replies: Arc<Mutex<HashMap<String, (u16, Value)>>>,
        hits: Arc<Mutex<Vec<(String, String)>>>,
    }

    async fn node(host: &str) -> Node {
        let listener = tokio::net::TcpListener::bind((host, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shown = if host == "127.0.0.1" {
            "localhost"
        } else {
            host
        };
        let node = Node {
            port,
            url: format!("http://{shown}:{port}/v1"),
            replies: Arc::default(),
            hits: Arc::default(),
        };
        let own = node.clone();
        let routes = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let path = request.uri().path().to_owned();
            let auth = request
                .headers()
                .get("authorization")
                .map_or(String::new(), |value| value.to_str().unwrap().into());
            own.hits.lock().unwrap().push((path.clone(), auth));
            let (status, body) = own
                .replies
                .lock()
                .unwrap()
                .get(&path)
                .cloned()
                .unwrap_or((404, json!({})));
            std::future::ready((
                axum::http::StatusCode::from_u16(status).unwrap(),
                axum::Json(body),
            ))
        });
        tokio::spawn(async move { axum::serve(listener, routes).await });
        node
    }

    impl Node {
        fn say(&self, path: &str, status: u16, body: Value) {
            self.replies
                .lock()
                .unwrap()
                .insert(path.into(), (status, body));
        }
        fn hits(&self) -> usize {
            self.hits.lock().unwrap().len()
        }
        async fn serving(host: &str, model: &str) -> Node {
            let node = node(host).await;
            let listing = json!({"data": [{"id": model, "meta": {"n_ctx": 24576}}]});
            node.say("/v1/models", 200, listing);
            node
        }
    }

    /// A folder that only root can write to, all the way up; None when the test does not run as root.
    fn protected_folder() -> Option<tempfile::TempDir> {
        let folder = tempfile::tempdir_in(std::env::var("HOME").ok()?).ok()?;
        folder
            .path()
            .ancestors()
            .all(|at| std::fs::metadata(at).is_ok_and(|i| i.uid() == 0 && i.mode() & 0o022 == 0))
            .then_some(folder)
    }

    fn receipt(endpoint: &str, model: &str) -> Value {
        json!({
            "schema": 1, "engine": "llamacpp", "backend": "cuda", "endpoint": endpoint,
            "endpoint_aliases": [], "model": model, "captured_unix_s": py::now() - 1.0,
            "expires_unix_s": py::now() + 60.0, "container_id": "c", "image_id": "i",
            "process_id": 42, "executable_sha256": "a".repeat(64), "source_commit": "b".repeat(40),
            "actual_native_device": "card", "native_gpu_layers": 12, "native_gpu_buffer_bytes": 4096
        })
    }

    fn changed(valid: &Value, field: &str, value: Value) -> Value {
        let mut other = valid.clone();
        other[field] = value;
        other
    }

    /// An App whose light and heavy lanes are these two servers.
    fn app_of(light: &Node, heavy: &Node, toml: &str, more: &[(&str, &str)]) -> Arc<App> {
        let port = light.port.to_string();
        let mut env = vec![
            ("MIOS_PORTS_LLM_LIGHT", port.as_str()),
            ("MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "brain"),
            ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY", heavy.url.as_str()),
            ("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY_MODEL", "big"),
            ("MIOS_IDENTITY_HOSTNAME", "here"),
            ("MIOS_GPU_STATE_FILE", "/nonexistent"),
        ];
        env.extend(more);
        App::for_test(toml, &env)
    }

    #[test]
    fn a_receipt_must_prove_this_lane_and_be_fresh() {
        let url = "http://heavy.invalid/v1";
        let policy = EnginePolicy {
            table: json!({"primary_receipt_max_age_s": 120}),
            selector: "auto".into(),
            refused: None,
        };
        let valid = receipt(url, "big");
        let ok = |payload: &Value, selector: &str| {
            check_receipt(payload, url, "big", &policy, selector).is_ok()
        };
        assert!(ok(&valid, "auto"));
        assert!(!ok(&valid, "llamacpp-vulkan"));
        assert!(ok(
            &changed(&valid, "backend", json!("vulkan")),
            "llamacpp-vulkan"
        ));
        let now = py::now();
        for (field, value) in [
            ("schema", json!(true)),
            ("engine", json!("sglang")),
            ("backend", json!("cpu")),
            ("model", json!("other")),
            ("process_id", json!(true)),
            ("executable_sha256", json!("alias")),
            ("source_commit", json!("unknown")),
            ("actual_native_device", json!(" ")),
            ("image_id", json!("")),
            ("container_id", Value::Null),
            ("endpoint_aliases", json!("localhost")),
            ("endpoint_aliases", json!(["http://${HOST}/v1"])),
            ("captured_unix_s", json!(now + 30.0)),
            ("captured_unix_s", json!(now - 121.0)),
            ("expires_unix_s", json!(now - 1.0)),
            ("expires_unix_s", json!(now + 1000.0)),
            ("expires_unix_s", json!(true)),
            ("native_gpu_layers", json!(0)),
            ("native_gpu_buffer_bytes", json!(1.5)),
            ("endpoint", json!("http://other.invalid/v1")),
        ] {
            assert!(
                !ok(&changed(&valid, field, value.clone()), "auto"),
                "{field} {value}"
            );
        }
        let mut aliased = changed(&valid, "endpoint", json!("http://other.invalid/v1"));
        aliased["endpoint_aliases"] = json!([format!("{url}/")]);
        assert!(ok(&aliased, "auto"));
    }

    #[test]
    fn a_receipt_that_others_can_write_is_not_read() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let Some(folder) = protected_folder() else {
            return;
        };
        let path = folder.path().join("primary.json");
        let mode = |at: &Path, bits| {
            std::fs::set_permissions(at, PermissionsExt::from_mode(bits)).unwrap()
        };
        std::fs::write(&path, "{\"schema\": 1}").unwrap();
        mode(&path, 0o644);
        assert_eq!(read_receipt(&path), Ok(json!({"schema": 1})));
        let link = folder.path().join("link.json");
        symlink(&path, &link).unwrap();
        assert!(read_receipt(&link).is_err());
        mode(&path, 0o666);
        assert!(read_receipt(&path).is_err());
        mode(&path, 0o644);
        std::os::unix::fs::chown(&path, Some(65534), None).unwrap();
        assert!(read_receipt(&path).is_err());
        std::os::unix::fs::chown(&path, Some(0), None).unwrap();
        mode(folder.path(), 0o777);
        assert!(read_receipt(&path).is_err());
        mode(folder.path(), 0o700);
        std::fs::write(&path, vec![b' '; 65537]).unwrap();
        assert_eq!(read_receipt(&path), Err("oversized primary receipt"));
        assert!(read_receipt(folder.path()).is_err());
        assert!(read_receipt(Path::new("primary.json")).is_err());
        let fifo = folder.path().join("fifo");
        assert!(std::process::Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        assert!(read_receipt(&fifo).is_err());
    }

    #[tokio::test]
    async fn the_heavy_lane_leads_only_while_its_receipt_is_valid() {
        let Some(folder) = protected_folder() else {
            return;
        };
        let light = Node::serving("127.0.0.1", "brain").await;
        let heavy = Node::serving("127.0.0.1", "big").await;
        let path = folder.path().join("primary.json");
        let write = |payload: &Value| std::fs::write(&path, payload.to_string()).unwrap();
        let valid = receipt(&heavy.url, "big");
        write(&valid);
        let toml = |selector: &str| {
            format!(
                "[ai]\nheavy_engine = \"{selector}\"\n[ai.engine_policy]\nprimary_receipt_file = \"{}\"\n",
                path.display()
            )
        };
        let app = app_of(&light, &heavy, &toml("auto"), &[]);
        let floor = (light.url.clone(), "brain".to_owned());
        assert!(lane_resolver_current(&app).is_none());
        // The probe carries the heavy lane's own key.
        app.part::<Config>()
            .agent_auth_by_hostport
            .lock()
            .unwrap()
            .insert(
                config::hostport(&heavy.url).into(),
                "Authorization: Bearer own".into(),
            );
        let lead = (heavy.url.clone(), "big".to_owned());
        assert_eq!(pick_tool_backend(&app).await, Ok(lead.clone()));
        assert_eq!(leading_card(&app).await, Some(lead.clone()));
        assert_eq!(
            *heavy.hits.lock().unwrap(),
            [("/v1/models".to_owned(), "Bearer own".to_owned())]
        );
        assert!(heavy_lane_up(&app).await && heavy_lane_up(&app).await);
        assert_eq!(heavy.hits(), 2);
        let snapshot = lane_resolver_current(&app).unwrap().snapshot();
        assert_eq!(snapshot["chains"]["tool"], json!(["heavy", "light"]));
        assert_eq!(snapshot["lanes"].as_object().unwrap().len(), 3);
        assert_eq!(
            pick_tool_backend_alternative(&app, &[lead]).await,
            Some(floor.clone())
        );

        write(&changed(&valid, "expires_unix_s", json!(py::now() - 1.0)));
        assert_eq!(pick_tool_backend(&app).await, Ok(floor.clone()));
        assert_eq!(leading_card(&app).await, None);
        assert!(!heavy_lane_up(&app).await);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(pick_tool_backend(&app).await, Ok(floor.clone()));

        write(&valid);
        let before = heavy.hits();
        for selector in ["vllm", "sglang,vllm,light", "light"] {
            let app = app_of(&light, &heavy, &toml(selector), &[]);
            assert_eq!(pick_tool_backend(&app).await, Ok(floor.clone()));
        }
        let state = folder.path().join("state");
        std::fs::write(&state, "VM_ATTACHED\n").unwrap();
        let env = [("MIOS_GPU_STATE_FILE", state.to_str().unwrap())];
        let app = app_of(&light, &heavy, &toml("auto"), &env);
        assert_eq!(pick_tool_backend(&app).await, Ok(floor));
        assert_eq!(heavy.hits(), before);

        heavy.say("/v1/models", 200, json!({"data": [{"id": "other"}]}));
        let app = app_of(&light, &heavy, &toml("auto"), &[]);
        assert_eq!(pick_tool_backend(&app).await.unwrap().1, "brain");
    }

    #[tokio::test]
    async fn an_unreadable_setting_still_leaves_the_light_lane() {
        let light = Node::serving("127.0.0.1", "brain").await;
        let env = [("MIOS_AGENT_PIPE_LANE_COOLDOWN", "soon")];
        let app = app_of(&light, &light, "", &env);
        assert_eq!(
            pick_tool_backend(&app).await,
            Ok((light.url.clone(), "brain".into()))
        );
        assert_eq!(pick_tool_backend_alternative(&app, &[]).await, None);
        assert!(lane_resolver_current(&app).is_none());
    }

    fn keygen(folder: &Path, args: &[&str]) {
        let done = std::process::Command::new("ssh-keygen")
            .current_dir(folder)
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    fn sign(folder: &Path, key: &str, namespace: &str, payload: &Value) -> Value {
        let text = payload.to_string();
        std::fs::write(folder.join("receipt"), &text).unwrap();
        keygen(
            folder,
            &["-q", "-Y", "sign", "-f", key, "-n", namespace, "receipt"],
        );
        let signature = folder.join("receipt.sig");
        let envelope =
            json!({"payload": text, "signature": std::fs::read_to_string(&signature).unwrap()});
        std::fs::remove_file(signature).unwrap();
        envelope
    }

    const NAMESPACE: &str = "mios-primary-inference-v1";

    #[tokio::test]
    async fn only_the_pinned_key_signs_for_a_peer() {
        let folder = tempfile::tempdir().unwrap();
        let at = folder.path();
        for name in ["peer", "stranger"] {
            keygen(at, &["-q", "-t", "ed25519", "-N", "", "-C", "", "-f", name]);
        }
        let key = std::fs::read_to_string(at.join("peer.pub")).unwrap();
        let pinned = format!("# note\npeer.invalid,other.invalid {key}");
        let payload = json!({"schema": 1});
        let good = sign(at, "peer", NAMESPACE, &payload);
        assert_eq!(
            signed_by("other.invalid", &pinned, &good).await,
            Ok(payload.clone())
        );
        assert!(signed_by("third.invalid", &pinned, &good).await.is_err());
        for bad in [
            sign(at, "stranger", NAMESPACE, &payload),
            sign(at, "peer", "file", &payload),
            changed(&good, "payload", json!("{\"schema\": 2}")),
            json!({"payload": "{}"}),
        ] {
            assert!(signed_by("peer.invalid", &pinned, &bad).await.is_err());
        }
    }

    #[tokio::test]
    async fn the_largest_signed_card_of_the_mesh_leads() {
        let Some(folder) = protected_folder() else {
            return;
        };
        let at = folder.path();
        for name in ["peer", "stranger"] {
            keygen(at, &["-q", "-t", "ed25519", "-N", "", "-C", "", "-f", name]);
        }
        let key = std::fs::read_to_string(at.join("peer.pub")).unwrap();
        std::fs::write(at.join("pinned"), format!("127.0.0.2,127.0.0.3 {key}")).unwrap();

        let light = Node::serving("127.0.0.1", "brain").await;
        let small = Node::serving("127.0.0.2", "big").await;
        let large = Node::serving("127.0.0.3", "big").await;
        for peer in [&small, &large] {
            let own = receipt(&format!("http://127.0.0.1:{}/v1", peer.port), "big");
            peer.say("/primary.json", 200, sign(at, "peer", NAMESPACE, &own));
            peer.say("/slots", 200, json!([]));
        }
        let toml = format!(
            "[dispatch]\ncompact_context = 32768\n[llamacpp.sharing]\nssh_known_hosts = \"{}\"\n\
             [blades.a]\nvram_budget_mb = 24576\n[blades.b]\nvram_budget_mb = 8192\n\
             [nodes.small]\nlane = \"gpu\"\nendpoint = \"{}\"\nmodel = \"big\"\nblade = \"b\"\n\
             [nodes.large]\nlane = \"gpu\"\nendpoint = \"{}/\"\nmodel = \"big\"\nblade = \"a\"\n\
             [nodes.processor]\nlane = \"cpu\"\nendpoint = \"http://127.0.0.4:1/v1\"\nmodel = \"big\"\n\
             [nodes.off]\nlane = \"gpu\"\nendpoint = \"http://127.0.0.4:1/v1\"\nmodel = \"big\"\nenabled = false\n",
            at.join("pinned").display(),
            small.url,
            large.url
        );
        let new = || app_of(&light, &light, &toml, &[]);
        let first = async |app: Arc<App>| pick_tool_backend(&app).await.unwrap().0;

        let app = new();
        assert!(!is_compact_lane(&app, &large.url));
        assert_eq!(first(app.clone()).await, large.url);
        assert!(is_compact_lane(&app, &format!("{}/", large.url)));
        let chain = lane_resolver_current(&app).unwrap().snapshot()["chains"]["tool"].clone();
        assert_eq!(chain, json!(["node:large", "node:small", "heavy", "light"]));
        large.say("/slots", 503, json!({}));
        assert_eq!(first(app.clone()).await, small.url);
        small.say("/slots", 503, json!({}));
        assert_eq!(first(app).await, large.url);

        // A peer still leads while a virtual machine holds this machine's own card.
        assert_eq!(
            first(app_of(
                &light,
                &light,
                &toml,
                &[("MIOS_GPU_STATE", "VM_ATTACHED")]
            ))
            .await,
            large.url
        );

        let own = receipt(&format!("http://127.0.0.1:{}/v1", large.port), "big");
        small.say("/primary.json", 404, json!({}));
        for bad in [
            sign(at, "stranger", NAMESPACE, &own),
            sign(
                at,
                "peer",
                NAMESPACE,
                &changed(&own, "endpoint", json!("http://127.0.0.1:1/v1")),
            ),
            sign(
                at,
                "peer",
                NAMESPACE,
                &changed(&own, "native_gpu_layers", json!(0)),
            ),
            json!({"payload": "x".repeat(70000), "signature": ""}),
        ] {
            large.say("/primary.json", 200, bad);
            assert_eq!(first(new()).await, light.url);
        }

        // This machine's own receipt does not make a peer's address lead without the peer's proof.
        let path = at.join("primary.json");
        std::fs::write(&path, receipt(&large.url, "big").to_string()).unwrap();
        let toml = format!(
            "{toml}[ai.engine_policy]\nprimary_receipt_file = \"{}\"\n",
            path.display()
        );
        assert_eq!(first(app_of(&light, &large, &toml, &[])).await, light.url);
    }

    #[tokio::test]
    async fn a_stage_keeps_what_it_was_given_unless_it_is_the_default() {
        let light = Node::serving("127.0.0.1", "brain").await;
        let toml = "[ai]\nagent_model = \"MiOS AI\"\n[owui]\nmodel_id = \"mios-ai\"\n";
        let env = [
            ("MIOS_REFINE_MODEL", "brain"),
            ("MIOS_AGENT_PIPE_BACKEND_LIGHT", "1"),
            ("MIOS_AI_MODEL", "stack"),
            ("MIOS_PORTS_CPU_NODE", "1"),
        ];
        let app = app_of(&light, &light, toml, &env);
        let floor = light.url.as_str();
        let pick = async |endpoint: &str, model: &str, env: &[&str], explicit| {
            pick_inference_backend(&app, endpoint, model, &[], env, explicit)
                .await
                .unwrap()
        };
        let pair = |url: &str, model: &str| (url.to_owned(), model.to_owned());
        assert_eq!(
            pick(
                "http://custom.invalid/v1/chat/completions",
                "brain",
                &[],
                false
            )
            .await,
            pair("http://custom.invalid/v1", "brain")
        );
        assert_eq!(
            pick("http://custom.invalid/v1/", "brain", &[], false).await,
            pair("http://custom.invalid/v1", "brain")
        );
        assert_eq!(pick("", "x", &[], false).await, pair("", "x"));
        assert_eq!(pick(floor, "small", &[], false).await, pair(floor, "small"));
        assert_eq!(light.hits(), 0);
        assert_eq!(
            pick(floor, "stack", &["MIOS_REFINE_MODEL"], false).await,
            pair(floor, "stack")
        );
        assert_eq!(pick(floor, "stack", &[], true).await, pair(floor, "stack"));
        assert!(lane_resolver_current(&app).is_none());
        // The default pair goes through the lanes, which name their own model.
        assert_eq!(pick(floor, "stack", &[], false).await, pair(floor, "brain"));
        assert!(lane_resolver_current(&app).is_some());

        for name in [json!("mios-ai"), json!("MiOS AI"), Value::Null, json!("")] {
            let chosen = pick_client_inference_backend(&app, &name).await;
            assert_eq!(chosen, Ok(pair(floor, "brain")), "{name}");
        }
        assert_eq!(
            pick_client_inference_backend(&app, &json!("mios-agent")).await,
            Ok(pair(floor, "mios-agent"))
        );
    }

    #[tokio::test]
    async fn a_model_that_only_the_processor_serves_goes_straight_to_it() {
        let light = node("127.0.0.1").await;
        let cpu = Node::serving("127.0.0.1", "x").await;
        let peer = json!({"llamaswap": {"type": "peer", "peerID": "cpu-node"}});
        let listing = json!({"data": [
            {"id": "cpu-node/brain", "meta": peer},
            {"id": "cpu-node/both", "meta": peer},
            {"id": "own", "meta": {"llamaswap": {"type": "model", "aliases": ["both"]}}},
        ]});
        light.say("/v1/models", 200, listing);
        let port = cpu.port.to_string();
        let env = [("MIOS_PORTS_CPU_NODE", port.as_str())];
        let app = app_of(&light, &light, "", &env);
        let ask = async |model: &str| should_bypass_light_cpu_proxy(&app, &light.url, model).await;
        assert!(!ask("own").await);
        assert!(ask("brain").await);
        assert_eq!(light.hits(), 2, "the processor had not been asked yet");
        assert!(ask("cpu-node/brain").await);
        assert!(!ask("both").await && !ask("unknown").await && !ask(" ").await);
        assert_eq!((light.hits(), cpu.hits()), (2, 1));
        assert!(!should_bypass_light_cpu_proxy(&app, "http://h:1/v1", "brain").await);
        assert_eq!(cpu_node_base(&app), format!("http://localhost:{port}/v1"));
        assert!(is_compact_lane(
            &app,
            &format!("{}/chat/completions", cpu.url)
        ));
        assert_eq!(
            pick_tool_backend(&app).await,
            Ok((cpu.url.clone(), "brain".into()))
        );
        assert_eq!(leading_card(&app).await, None);

        cpu.say("/v1/models", 503, json!({}));
        let app = app_of(&light, &light, "", &env);
        assert!(!should_bypass_light_cpu_proxy(&app, &light.url, "brain").await);
        let off = [env[0], ("MIOS_AGENT_PIPE_DIRECT_CPU_PROXY", "off")];
        let app = app_of(&light, &light, "", &off);
        let before = light.hits();
        assert!(!should_bypass_light_cpu_proxy(&app, &light.url, "brain").await);
        assert_eq!(light.hits(), before);
    }

    #[tokio::test]
    async fn a_shared_pool_without_a_lease_is_an_error_and_not_another_lane() {
        let light = Node::serving("127.0.0.1", "brain").await;
        let toml = "[llamacpp.distributed]\nmodel_name = \"pool\"\n\
                    [llamacpp.sharing]\nenabled = true\nroute_primary = ";
        let app = app_of(&light, &light, &format!("{toml}true\n"), &[]);
        assert!(pick_tool_backend(&app).await.is_err());
        assert_eq!(leading_card(&app).await, None);
        assert_eq!(pick_tool_backend_alternative(&app, &[]).await, None);

        let app = app_of(&light, &light, &format!("{toml}false\n"), &[]);
        let shared = pick_inference_backend(&app, &light.url, "pool", &[], &[], true).await;
        assert!(shared.is_err());
        let tried = [("http://h/v1".to_owned(), "pool".to_owned())];
        assert_eq!(pick_tool_backend_alternative(&app, &tried).await, None);
        assert_eq!(pick_tool_backend(&app).await.unwrap().0, light.url);
        assert_eq!(light.hits(), 0, "no lane was asked");
    }

    #[test]
    fn an_address_is_read_as_it_is_written() {
        let at = Address::of("http://Peer.Invalid:80/v1?x").unwrap();
        assert_eq!(
            (&*at.origin, &*at.host, &*at.port, &*at.path),
            ("http://Peer.Invalid:80", "peer.invalid", "80", "/v1")
        );
        assert_eq!(
            Address::of("http://[fd7a::1]:9/v1").unwrap().host,
            "fd7a::1"
        );
        assert!(Address::of("http://peer.invalid/v1").is_none());
        assert!(Address::of("peer.invalid:1").is_none());
    }
}
