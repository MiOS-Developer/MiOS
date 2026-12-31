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
    use std::{
        os::unix::fs::{chown, symlink, PermissionsExt},
        process::Command,
    };
    use tower::ServiceExt;

    /// One request a server saw.
    #[derive(Clone, Debug)]
    struct Hit {
        path: String,
        /// The Authorization header, "" when there was none.
        auth: String,
        body: Value,
    }

    /// A lane's server: replies by path (404 when none is set, never for status 0) and keeps what it saw.
    #[derive(Clone)]
    struct Node {
        port: u16,
        url: String,
        /// The only Authorization it accepts, "" for any.
        key: Arc<Mutex<&'static str>>,
        replies: Arc<Mutex<HashMap<String, (u16, Value)>>>,
        seen: Arc<Mutex<Vec<Hit>>>,
    }

    impl Node {
        /// A server that lists this model and answers its questions.
        async fn serving(host: &str, model: &str) -> Node {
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
                key: Arc::default(),
                replies: Arc::default(),
                seen: Arc::default(),
            };
            let own = node.clone();
            let answer = move |request: axum::extract::Request| {
                let own = own.clone();
                async move { own.answer(request).await }
            };
            let routes = axum::Router::new().fallback(answer);
            tokio::spawn(async move { axum::serve(listener, routes).await });
            let listing = json!({"data": [{"id": model, "meta": {"n_ctx": 24576}}]});
            node.say("/v1/models", 200, listing);
            let message = json!({"role": "assistant", "content": "READY"});
            let choices = json!([{"message": message, "finish_reason": "stop"}]);
            node.say("/v1/chat/completions", 200, json!({"choices": choices}));
            node
        }
        async fn answer(
            &self,
            request: axum::extract::Request,
        ) -> (axum::http::StatusCode, String) {
            let (parts, body) = request.into_parts();
            let auth = parts.headers.get("authorization");
            let auth = auth.map_or("", |value| value.to_str().unwrap()).to_owned();
            let path = parts.uri.path().to_owned();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let key = *held(&self.key);
            let reply = if key.is_empty() || key == auth {
                held(&self.replies).get(&path).cloned()
            } else {
                Some((401, json!({})))
            };
            let body = json_of(&body);
            held(&self.seen).push(Hit { path, auth, body });
            let (status, body) = reply.unwrap_or((404, json!({})));
            if status == 0 {
                return std::future::pending().await;
            }
            let status = axum::http::StatusCode::from_u16(status).unwrap();
            (status, body.to_string())
        }
        fn say(&self, path: &str, status: u16, body: Value) {
            held(&self.replies).insert(path.into(), (status, body));
        }
        /// What it saw since the last call.
        fn hits(&self) -> Vec<Hit> {
            std::mem::take(&mut *held(&self.seen))
        }
        fn paths(&self) -> Vec<String> {
            self.hits().into_iter().map(|hit| hit.path).collect()
        }
        fn lane(&self, model: &str) -> (String, String) {
            (self.url.clone(), model.to_owned())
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

    /// `[ai]` with this selector and the receipt in `folder`.
    fn ai(selector: &str, folder: &Path) -> String {
        format!(
            "[ai]\nheavy_engine = \"{selector}\"\n\
             [ai.engine_policy]\nprimary_receipt_file = \"{}/primary.json\"\n",
            folder.display()
        )
    }

    fn hold_key(app: &Arc<App>, node: &Node, key: &str) {
        let config = app.part::<Config>();
        held(&config.agent_auth_by_hostport).insert(
            config::hostport(&node.url).into(),
            format!("Authorization: {key}"),
        );
    }

    const NAMESPACE: &str = "mios-primary-inference-v1";

    fn keygen(folder: &Path, args: &[&str]) {
        let mut command = Command::new("ssh-keygen");
        let done = command.current_dir(folder).args(args).output().unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    /// The keys "peer" and "stranger" in `folder`; returns the public half of "peer".
    fn make_keys(folder: &Path) -> String {
        for name in ["peer", "stranger"] {
            keygen(
                folder,
                &["-q", "-t", "ed25519", "-N", "", "-C", "", "-f", name],
            );
        }
        std::fs::read_to_string(folder.join("peer.pub")).unwrap()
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

    fn receipts_prove_one_lane_for_a_while() {
        let url = "http://heavy.invalid/v1";
        let policy = EnginePolicy {
            table: json!({"primary_receipt_max_age_s": 120}),
            selector: "auto".into(),
            refused: None,
        };
        let valid = receipt(url, "big");
        let (now, other) = (py::now(), json!("http://other.invalid/v1"));
        let elsewhere = changed(&valid, "endpoint", other.clone());
        let old = changed(&valid, "captured_unix_s", json!(now - 121.0));
        for (payload, selector, proves) in [
            (valid.clone(), "auto", true),
            (valid.clone(), "llamacpp-vulkan", false),
            (
                changed(&valid, "backend", json!("vulkan")),
                "llamacpp-vulkan",
                true,
            ),
            (
                changed(&elsewhere, "endpoint_aliases", json!([format!("{url}/")])),
                "auto",
                true,
            ),
            (
                changed(&old, "expires_unix_s", json!(now + 1.0)),
                "auto",
                false,
            ),
        ] {
            let found = check_receipt(&payload, url, "big", &policy, selector);
            assert_eq!(found.is_ok(), proves, "{selector} {payload}");
        }
        for (field, value) in [
            ("schema", json!(true)),
            ("engine", json!("sglang")),
            ("backend", json!("cpu")),
            ("model", json!("other")),
            ("process_id", json!(true)),
            ("executable_sha256", json!("alias")),
            ("source_commit", json!("unknown")),
            ("actual_native_device", json!("")),
            ("actual_native_device", json!(" ")),
            ("image_id", json!("")),
            ("container_id", json!("")),
            ("container_id", Value::Null),
            ("endpoint_aliases", json!("localhost")),
            ("endpoint_aliases", json!(["http://${HOST}/v1"])),
            ("captured_unix_s", json!(now + 30.0)),
            ("captured_unix_s", json!(now - 121.0)),
            ("expires_unix_s", json!(now - 1.0)),
            ("expires_unix_s", json!(now + 1000.0)),
            ("expires_unix_s", json!(true)),
            // Infinity, as JSON has it.
            ("expires_unix_s", Value::Null),
            ("native_gpu_layers", json!(0)),
            ("native_gpu_buffer_bytes", json!(0)),
            ("native_gpu_buffer_bytes", json!(1.5)),
            ("endpoint", other),
        ] {
            let payload = changed(&valid, field, value.clone());
            let found = check_receipt(&payload, url, "big", &policy, "auto");
            assert!(found.is_err(), "{field} {value}");
        }
    }

    fn the_policy_names_the_engine_that_may_lead() {
        let by_env = [("MIOS_AGENT_PIPE_HEAVY_ENGINE", " Light ")];
        for (label, toml, env, selector, refused) in [
            ("nothing is set", "", &[][..], "auto", None),
            (
                "the environment wins",
                "[ai]\nheavy_engine = 'auto'",
                &by_env,
                "light",
                Some("light-only route explicitly selected"),
            ),
            (
                "another primary engine",
                "[ai.engine_policy]\nprimary = 'vllm'",
                &[],
                "auto",
                Some("primary engine policy requires llama.cpp"),
            ),
            (
                "no table",
                "[ai]\nengine_policy = 'llamacpp'",
                &[],
                "",
                Some("invalid engine policy"),
            ),
        ] {
            let policy = engine_policy(&App::for_test(toml, env));
            let found = (&*policy.selector, policy.refused);
            assert_eq!(found, (selector, refused), "{label}");
        }
    }

    fn receipts_that_others_can_write_are_not_read(folder: &Path) {
        let path = folder.join("primary.json");
        let mode = |at: &Path, bits| {
            std::fs::set_permissions(at, PermissionsExt::from_mode(bits)).unwrap()
        };
        std::fs::write(&path, "{\"schema\": 1}").unwrap();
        mode(&path, 0o644);
        assert_eq!(read_receipt(&path), Ok(json!({"schema": 1})));
        let link = folder.join("link.json");
        symlink(&path, &link).unwrap();
        let fifo = folder.join("fifo");
        let mut mkfifo = Command::new("mkfifo");
        assert!(mkfifo
            .args(["-m", "600"])
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        for at in [&link, &fifo, folder, Path::new("primary.json")] {
            assert!(read_receipt(at).is_err(), "{}", at.display());
        }
        for (label, bits, owner, folder_bits) in [
            ("a file others can write", 0o666, 0, 0o700),
            ("another owner", 0o644, 65534, 0o700),
            ("a folder others can write", 0o644, 0, 0o777),
        ] {
            mode(&path, bits);
            chown(&path, Some(owner), None).unwrap();
            mode(folder, folder_bits);
            assert!(read_receipt(&path).is_err(), "{label}");
            chown(&path, Some(0), None).unwrap();
            mode(&path, 0o644);
            mode(folder, 0o700);
            assert!(read_receipt(&path).is_ok(), "{label}, repaired");
        }
        std::fs::write(&path, vec![b' '; 65537]).unwrap();
        assert_eq!(read_receipt(&path), Err("oversized primary receipt"));
    }

    async fn only_the_pinned_key_signs_for_a_peer() {
        let folder = tempfile::tempdir().unwrap();
        let at = folder.path();
        let pinned = format!("# note\npeer.invalid,other.invalid {}", make_keys(at));
        let payload = json!({"schema": 1});
        let good = sign(at, "peer", NAMESPACE, &payload);
        let forged = changed(&good, "payload", json!("{\"schema\": 2}"));
        for (label, host, pinned, envelope, valid) in [
            ("signed", "other.invalid", &*pinned, good.clone(), true),
            (
                "another host",
                "third.invalid",
                &pinned,
                good.clone(),
                false,
            ),
            (
                "nobody is pinned",
                "peer.invalid",
                "# nobody\n",
                good,
                false,
            ),
            (
                "a key that nobody pinned",
                "peer.invalid",
                &pinned,
                sign(at, "stranger", NAMESPACE, &payload),
                false,
            ),
            (
                "a signature for something else",
                "peer.invalid",
                &pinned,
                sign(at, "peer", "file", &payload),
                false,
            ),
            ("another payload", "peer.invalid", &pinned, forged, false),
            (
                "no signature",
                "peer.invalid",
                &pinned,
                json!({"payload": "{}"}),
                false,
            ),
        ] {
            let found = signed_by(host, pinned, &envelope).await.ok();
            assert_eq!(found, valid.then(|| payload.clone()), "{label}");
        }
        for (url, parts) in [
            (
                "http://Peer.Invalid:80/v1?x",
                Some(["http://Peer.Invalid:80", "peer.invalid", "80", "/v1"]),
            ),
            (
                "http://[fd7a::1]:9/v1",
                Some(["http://[fd7a::1]:9", "fd7a::1", "9", "/v1"]),
            ),
            ("http://peer.invalid/v1", None),
            ("peer.invalid:1", None),
        ] {
            let found = Address::of(url).map(|at| [at.origin, at.host, at.port, at.path]);
            assert_eq!(found, parts.map(|parts| parts.map(str::to_owned)), "{url}");
        }
    }

    async fn this_machines_card_needs_its_own_receipt(folder: &Path) {
        let light = Node::serving("127.0.0.1", "brain").await;
        let heavy = Node::serving("127.0.0.1", "big").await;
        let path = folder.join("primary.json");
        let write = |payload: &Value| std::fs::write(&path, payload.to_string()).unwrap();
        let state = folder.join("state");
        let valid = receipt(&heavy.url, "big");
        let vulkan = changed(&valid, "backend", json!("vulkan"));
        let expired = changed(&valid, "expires_unix_s", json!(py::now() - 1.0));
        let (floor, lead) = (light.lane("brain"), heavy.lane("big"));
        let all = "AI_EXCLUSIVE\n";
        let (up, down, other) = ((200, "big"), (503, "big"), (200, "other"));
        // Each row: the selector, the receipt, the arbiter's word, what the lane answers, whether the card leads and
        // whether it is asked at all.
        for (selector, proof, arbiter, (status, model), leads, asked) in [
            ("auto", Some(&valid), all, up, true, true),
            ("auto", Some(&vulkan), all, up, true, true),
            ("llamacpp", Some(&valid), all, up, true, true),
            ("llamacpp", Some(&vulkan), all, up, true, true),
            ("llamacpp-vulkan", Some(&vulkan), all, up, true, true),
            ("llamacpp-vulkan", Some(&valid), all, up, false, false),
            ("vllm", Some(&valid), all, up, false, false),
            ("sglang", Some(&valid), all, up, false, false),
            ("sglang,vllm,light", Some(&valid), all, up, false, false),
            ("unknown", Some(&valid), all, up, false, false),
            ("light", Some(&valid), all, up, false, false),
            ("auto", Some(&expired), all, up, false, false),
            ("auto", None, all, up, false, false),
            ("auto", Some(&valid), "VM_ATTACHED\n", up, false, false),
            ("auto", Some(&valid), "DRAINING_SLEEP", up, false, false),
            ("auto", Some(&valid), "RESTORING_AI", up, false, false),
            ("auto", Some(&valid), all, down, false, true),
            ("auto", Some(&valid), all, other, false, true),
        ] {
            let backend = proof.map(|own| [&own["backend"], &own["expires_unix_s"]]);
            let label = format!("{selector}, {backend:?}, {arbiter:?}, {status} {model}");
            match proof {
                Some(payload) => write(payload),
                None => std::fs::remove_file(&path).unwrap(),
            }
            std::fs::write(&state, arbiter).unwrap();
            heavy.say("/v1/models", status, json!({"data": [{"id": model}]}));
            let env = [("MIOS_GPU_STATE_FILE", state.to_str().unwrap())];
            let app = app_of(&light, &heavy, &ai(selector, folder), &env);
            hold_key(&app, &heavy, "Bearer own");
            let policy = engine_policy(&app);
            assert_eq!(policy.selector, selector, "{label}: kept as it is written");
            let unknown = !["auto", "llamacpp", "llamacpp-vulkan", "light"].contains(&selector);
            let advice = policy.refused.is_some_and(|why| why.contains("migrate"));
            assert_eq!(advice, unknown, "{label}: the reason names the way out");
            let chain = match policy.refused {
                Some(_) => json!(["light"]),
                None => json!(["heavy", "light"]),
            };
            let view = lane_resolver(&app).unwrap().snapshot();
            assert_eq!(view["chains"]["tool"], chain, "{label}");

            let want = if leads { &lead } else { &floor };
            assert_eq!(pick_tool_backend(&app).await.as_ref(), Ok(want), "{label}");
            let card = leads.then(|| lead.clone());
            assert_eq!(leading_card(&app).await, card, "{label}");
            for _ in 0..2 {
                assert_eq!(heavy_lane_up(&app).await, leads, "{label}");
            }
            let hits = heavy.hits();
            if leads {
                assert_eq!(hits.len(), 2, "{label}: one pick and one probe, both kept");
            }
            assert_eq!(!hits.is_empty(), asked, "{label}");
            for hit in hits {
                assert_eq!(
                    (&*hit.path, &*hit.auth),
                    ("/v1/models", "Bearer own"),
                    "{label}"
                );
            }
            // A lease or a missing proof also holds for the address with a slash, which no lane has.
            let slash = (!leads).then(|| format!("{}/", heavy.url));
            for url in slash.into_iter().chain([heavy.url.clone()]) {
                let lane = Lane::new("any", url, "big");
                assert_eq!(
                    probe(&app, &lane, &[]).await,
                    leads,
                    "{label}: {}",
                    lane.url
                );
            }
            assert_eq!(!heavy.hits().is_empty(), asked, "{label}");
        }

        // Kept health does not outlive the proof.
        heavy.say("/v1/models", 200, json!({"data": [{"id": "big"}]}));
        for lost in [Some(&expired), None] {
            write(&valid);
            let app = app_of(&light, &heavy, &ai("auto", folder), &[]);
            assert!(lane_resolver_current(&app).is_none());
            assert_eq!(pick_tool_backend(&app).await, Ok(lead.clone()));
            assert!(heavy_lane_up(&app).await);
            let resolver = lane_resolver_current(&app).unwrap();
            assert!(Arc::ptr_eq(&resolver, &lane_resolver(&app).unwrap()));
            assert_eq!(
                resolver.snapshot()["chains"]["tool"],
                json!(["heavy", "light"])
            );
            heavy.hits();
            match lost {
                Some(payload) => write(payload),
                None => std::fs::remove_file(&path).unwrap(),
            }
            assert_eq!(pick_tool_backend(&app).await, Ok(floor.clone()));
            assert_eq!(leading_card(&app).await, None);
            assert!(!heavy_lane_up(&app).await);
            assert_eq!(heavy.paths(), [""; 0]);
            write(&valid);
            let next = pick_tool_backend_alternative(&app, std::slice::from_ref(&lead)).await;
            assert_eq!(
                next,
                Some(floor.clone()),
                "the lane that failed is not offered"
            );
        }

        // Without a resolver the heavy lane is asked directly.
        let unreadable = [("MIOS_AGENT_PIPE_LANE_COOLDOWN", "soon")];
        let gone = Node {
            url: "http://localhost:1/v1".into(),
            ..heavy.clone()
        };
        for (heavy, proven, want) in [
            (&heavy, true, &lead),
            (&heavy, false, &floor),
            (&gone, true, &floor),
        ] {
            let endpoint = if proven {
                &heavy.url
            } else {
                "http://other.invalid/v1"
            };
            write(&receipt(endpoint, "big"));
            let app = app_of(&light, heavy, &ai("auto", folder), &unreadable);
            assert_eq!(
                pick_tool_backend(&app).await.as_ref(),
                Ok(want),
                "{}",
                heavy.url
            );
            assert_eq!(heavy_lane_up(&app).await, *want == lead, "{}", heavy.url);
            assert_eq!(pick_tool_backend_alternative(&app, &[]).await, None);
            assert!(lane_resolver_current(&app).is_none());
        }
    }

    /// Neither configuration nor a name makes another address a lane that can lead, or the light one a heavy one.
    async fn only_known_lanes_are_asked() {
        let light = Node::serving("127.0.0.1", "brain").await;
        let heavy = Node::serving("127.0.0.1", "big").await;
        let other = Node::serving("127.0.0.2", "remote").await;
        let old_number = (11400 + 41).to_string();
        let card = |machine: &str, id: u8| {
            format!("{{machine = '{machine}', physical_id = '{id}', sglang_probe = true, backend = 'cuda'}}")
        };
        let sglang = |devices: &[String]| {
            let devices = devices.join(", ");
            format!("[ai.engine_policy]\nprimary = 'llamacpp'\nsupplementary = 'sglang'\ndevices = [{devices}]\n")
        };
        let node = |name: &str| {
            format!(
                "[nodes.{name}]\nendpoint = '{}'\nmodel = 'remote'\n",
                other.url
            )
        };
        let named = [("MIOS_AGENT_PIPE_TOOL_BACKEND_VLLM", other.url.as_str())];
        for (label, toml, env) in [
            (
                "one card for another engine",
                sglang(&[card("local", 1)]),
                &[][..],
            ),
            (
                "two cards",
                sglang(&[card("local", 1), card("local", 2)]),
                &[],
            ),
            ("far cards", sglang(&[card("far", 1), card("far", 2)]), &[]),
            ("an old node", node("local-vllm"), &[]),
            ("an old variable", String::new(), &named),
            (
                "remote escalation",
                format!("[ai]\nremote_escalation = 'on'\n{}", node("remote-lane")),
                &[],
            ),
        ] {
            for state in [AI_EXCLUSIVE, "VM_ATTACHED"] {
                let mut env = env.to_vec();
                env.push(("MIOS_GPU_STATE", state));
                let app = app_of(&light, &heavy, &toml, &env);
                assert_eq!(
                    pick_tool_backend(&app).await,
                    Ok(light.lane("brain")),
                    "{label}"
                );
                let tried = [light.lane("brain")];
                assert_eq!(
                    pick_tool_backend_alternative(&app, &tried).await,
                    None,
                    "{label}"
                );
                let view = lane_resolver(&app).unwrap().snapshot();
                let ids: Vec<_> = view["lanes"].as_object().unwrap().keys().collect();
                assert_eq!(ids, ["light", "cpu_node", "heavy"], "{label}");
                assert_eq!(view["lanes"]["heavy"]["url"], heavy.url, "{label}");
                assert_eq!(view["chains"]["tool"], json!(["heavy", "light"]), "{label}");
            }
        }
        assert_eq!((heavy.paths(), other.paths()), (vec![], vec![]));

        light.hits();
        for name in ["heavy-vllm-light", &old_number] {
            let url = format!("http://localhost:{}/{name}/v1", light.port);
            light.say(&format!("/{name}/v1/models"), 200, json!({}));
            let env = [
                ("MIOS_AGENT_PIPE_TOOL_BACKEND", url.as_str()),
                ("MIOS_GPU_STATE", "VM_ATTACHED"),
            ];
            let app = app_of(&light, &heavy, "", &env);
            let lanes = lane_resolver(&app).unwrap();
            let lane = lanes.pick(&app, "tool").await.unwrap();
            assert_eq!(lane.url, url, "{name}");
            assert_eq!(lanes.snapshot()["health"]["light"][1], true, "{name}");
            assert_eq!(light.paths(), [format!("/{name}/v1/models")]);
        }
    }

    async fn the_largest_signed_card_of_the_mesh_leads(at: &Path) {
        let key = make_keys(at);
        std::fs::write(at.join("pinned"), format!("127.0.0.2,127.0.0.3 {key}")).unwrap();
        let light = Node::serving("127.0.0.1", "brain").await;
        let small = Node::serving("127.0.0.2", "big").await;
        let large = Node::serving("127.0.0.3", "big").await;
        let unasked = Node::serving("127.0.0.4", "big").await;
        for peer in [&small, &large] {
            let own = receipt(&format!("http://127.0.0.1:{}/v1", peer.port), "big");
            peer.say("/primary.json", 200, sign(at, "peer", NAMESPACE, &own));
            peer.say("/slots", 200, json!([]));
        }
        let node = |name: &str, kind: &str, url: &str, more: &str| {
            format!("[nodes.{name}]\nlane = '{kind}'\nendpoint = '{url}'\nmodel = 'big'\n{more}\n")
        };
        let toml = [
            format!(
                "[dispatch]\ncompact_context = 32768\n[blades.a]\nvram_budget_mb = 24576\n\
                 [blades.b]\nvram_budget_mb = 8192\n\
                 [llamacpp.sharing]\nssh_known_hosts = '{}/pinned'\n",
                at.display()
            ),
            node("small", "gpu", &small.url, "blade = 'b'"),
            node("large", "gpu", &format!("{}/", large.url), "blade = 'a'"),
            node("processor", "cpu", &unasked.url, "blade = 'a'"),
            node("off", "gpu", &unasked.url, "enabled = false"),
            node("own", "gpu", "http://localhost:1/v1", "blade = 'a'"),
        ]
        .concat();
        let new = |env| app_of(&light, &light, &toml, env);
        let first = async |app: &Arc<App>| pick_tool_backend(app).await.unwrap().0;

        let app = new(&[]);
        assert!(!is_compact_lane(&app, &large.url));
        for (label, large_slots, small_slots, leader) in [
            ("both are free", 200, 200, &large),
            ("the large one is busy", 503, 200, &small),
            (
                "a busy card is still faster than the processor",
                503,
                503,
                &large,
            ),
        ] {
            large.say("/slots", large_slots, json!({}));
            small.say("/slots", small_slots, json!({}));
            assert_eq!(first(&app).await, leader.url, "{label}");
        }
        let chain = &lane_resolver_current(&app).unwrap().snapshot()["chains"]["tool"];
        assert_eq!(
            *chain,
            json!(["node:large", "node:small", "heavy", "light"])
        );
        assert!(is_compact_lane(&app, &format!("{}/", large.url)));
        held(&app.part::<LaneState>().contexts).insert(large.url.clone(), Some(65536));
        assert!(!is_compact_lane(&app, &large.url));
        // A peer still leads while a virtual machine holds this machine's own card.
        let attached = new(&[("MIOS_GPU_STATE", "VM_ATTACHED")]);
        assert_eq!(first(&attached).await, large.url);

        let own = receipt(&format!("http://127.0.0.1:{}/v1", large.port), "big");
        let but =
            |field: &str, value: Value| sign(at, "peer", NAMESPACE, &changed(&own, field, value));
        small.say("/primary.json", 404, json!({}));
        for (label, envelope) in [
            ("a stranger", sign(at, "stranger", NAMESPACE, &own)),
            ("another purpose", sign(at, "peer", "file", &own)),
            (
                "another lane",
                but("endpoint", json!("http://127.0.0.1:1/v1")),
            ),
            ("another model", but("model", json!("other"))),
            ("no card", but("native_gpu_layers", json!(0))),
            ("expired", but("expires_unix_s", json!(py::now() - 1.0))),
            (
                "too long",
                json!({"payload": "x".repeat(70000), "signature": ""}),
            ),
        ] {
            large.say("/primary.json", 200, envelope);
            assert_eq!(first(&new(&[])).await, light.url, "{label}");
        }
        large.say("/primary.json", 200, sign(at, "peer", NAMESPACE, &own));
        assert_eq!(first(&new(&[])).await, large.url, "valid again");
        std::fs::write(at.join("pinned"), "# nobody\n").unwrap();
        assert_eq!(first(&new(&[])).await, light.url, "no pinned key");
        assert_eq!(unasked.paths(), [""; 0]);

        // This machine's own receipt does not make a peer's address lead without the peer's proof.
        let own = receipt(&large.url, "big").to_string();
        std::fs::write(at.join("primary.json"), own).unwrap();
        let app = app_of(&light, &large, &format!("{toml}{}", ai("auto", at)), &[]);
        assert_eq!(first(&app).await, light.url);
    }

    #[tokio::test]
    async fn a_card_leads_only_while_its_engine_is_proven() {
        receipts_prove_one_lane_for_a_while();
        the_policy_names_the_engine_that_may_lead();
        only_the_pinned_key_signs_for_a_peer().await;
        only_known_lanes_are_asked().await;
        for block in 0..3 {
            let Some(folder) = protected_folder() else {
                return;
            };
            match block {
                0 => receipts_that_others_can_write_are_not_read(folder.path()),
                1 => this_machines_card_needs_its_own_receipt(folder.path()).await,
                _ => the_largest_signed_card_of_the_mesh_leads(folder.path()).await,
            }
        }
    }

    async fn a_stage_keeps_what_it_was_given_unless_it_is_the_default() {
        let light = Node::serving("127.0.0.1", "brain").await;
        let floor = light.url.as_str();
        let toml = "[ai]\nagent_model = \"MiOS AI\"\n[owui]\nmodel_id = \"mios-ai\"\n";
        let env = [
            ("MIOS_REFINE_MODEL", "brain"),
            ("MIOS_REFINE_ENDPOINT", floor),
            ("MIOS_AGENT_PIPE_BACKEND_LIGHT", "1"),
            ("MIOS_AI_MODEL", "stack"),
            ("MIOS_PORTS_CPU_NODE", "1"),
        ];
        let app = app_of(&light, &light, toml, &env);
        for (endpoint, model, url) in [
            ("http://h.invalid/v1", "brain", "http://h.invalid/v1"),
            ("http://h.invalid/v1/", "brain", "http://h.invalid/v1"),
            (
                "http://h.invalid/v1/chat/completions",
                "brain",
                "http://h.invalid/v1",
            ),
            ("", "x", ""),
            (floor, "small", floor),
        ] {
            let found = pick_inference_backend(&app, endpoint, model, &[], &[], false).await;
            assert_eq!(found, Ok((url.into(), model.into())), "{endpoint}");
        }
        assert!(lane_resolver_current(&app).is_none());
        assert_eq!(light.paths(), [""; 0], "no lane was asked");

        let url = &["MIOS_REFINE_ENDPOINT"][..];
        let model = &["MIOS_REFINE_MODEL"][..];
        let none: [&[&str]; 2] = [&[], &[]];
        // "stack" is a default model too; the lanes answer with their own model, "brain".
        for (label, asked, by, explicit, answered) in [
            ("a named url", "stack", [url, &[]], false, "stack"),
            ("a named model", "stack", [&[], model], false, "stack"),
            ("an explicit model", "stack", none, true, "stack"),
            ("unset names", "stack", [&["X"], &["Y"]], false, "brain"),
            ("the default", "stack", none, false, "brain"),
        ] {
            let app = app_of(&light, &light, toml, &env);
            let [by_url, by_model] = by;
            let found =
                pick_inference_backend(&app, floor, asked, by_url, by_model, explicit).await;
            assert_eq!(found, Ok(light.lane(answered)), "{label}");
            let by_lanes = lane_resolver_current(&app).is_some();
            assert_eq!(by_lanes, answered == "brain", "{label}");
        }

        // Every name that the model list shows selects the configured model.
        let app = app_of(&light, &light, toml, &env);
        let listing = call(
            &app,
            crate::federation::http_caps::router(),
            "/v1/models",
            None,
        )
        .await;
        let keys = ["id", "slug", "name", "display_name"];
        let shown = listing["data"].as_array().unwrap().iter();
        let mut names: Vec<Value> = shown
            .flat_map(|row| keys.map(|key| row[key].clone()))
            .collect();
        names.sort_by_key(Value::to_string);
        names.dedup();
        assert_eq!(names, [json!("MiOS AI"), json!("mios-ai")]);
        names.extend([Value::Null, json!("")]);
        for name in names {
            let chosen = pick_client_inference_backend(&app, &name).await;
            assert_eq!(chosen, Ok(light.lane("brain")), "{name}");
        }
        let chosen = pick_client_inference_backend(&app, &json!("mios-agent")).await;
        assert_eq!(chosen, Ok(light.lane("mios-agent")));
    }

    async fn a_model_that_only_the_processor_serves_goes_straight_to_it() {
        let light = Node::serving("127.0.0.1", "brain").await;
        let cpu = Node::serving("127.0.0.1", "x").await;
        let peer = json!({"llamaswap": {"type": "peer", "peerID": "cpu-node"}});
        let listing = json!({"data": [
            {"id": "cpu-node/brain", "meta": peer},
            {"id": "cpu-node/mios-agent-cpu", "meta": peer},
            {"id": "cpu-node/both", "meta": peer},
            {"id": "own", "meta": {"llamaswap": {"type": "model", "aliases": ["both"]}}},
        ]});
        light.say("/v1/models", 200, listing.clone());
        let port = cpu.port.to_string();
        let env = [("MIOS_PORTS_CPU_NODE", port.as_str())];
        let app = app_of(&light, &light, "", &env);
        // The last column: how often the proxy and the processor are asked for this answer.
        for (endpoint, model, direct, asked) in [
            (&*light.url, "own", false, (1, 0)),
            // The processor had not been asked yet, so both are.
            (&light.url, "brain", true, (1, 1)),
            (&light.url, "mios-agent-cpu", true, (0, 0)),
            (&light.url, "cpu-node/brain", true, (0, 0)),
            (&light.url, "both", false, (0, 0)),
            (&light.url, "unknown", false, (0, 0)),
            (&light.url, " ", false, (0, 0)),
            ("http://h:1/v1", "brain", false, (0, 0)),
        ] {
            let found = should_bypass_light_cpu_proxy(&app, endpoint, model).await;
            let hits = (light.hits().len(), cpu.hits().len());
            assert_eq!((found, hits), (direct, asked), "{endpoint} {model}");
        }
        assert_eq!(cpu_node_base(&app), format!("http://localhost:{port}/v1"));
        assert!(is_compact_lane(
            &app,
            &format!("{}/chat/completions", cpu.url)
        ));
        assert_eq!(pick_tool_backend(&app).await, Ok(cpu.lane("brain")));
        assert_eq!(leading_card(&app).await, None);

        let own = json!({"data": [{"id": "brain", "meta": {"llamaswap": {"type": "model"}}}]});
        let off = ("MIOS_AGENT_PIPE_DIRECT_CPU_PROXY", "off");
        for (label, listing, status, env, asked) in [
            ("the proxy runs it itself", &own, 200, &[env[0]][..], (1, 0)),
            ("the processor is down", &listing, 503, &[env[0]], (1, 1)),
            ("switched off", &listing, 200, &[env[0], off], (0, 0)),
        ] {
            light.say("/v1/models", 200, listing.clone());
            cpu.say("/v1/models", status, json!({}));
            let app = app_of(&light, &light, "", env);
            light.hits();
            cpu.hits();
            let found = should_bypass_light_cpu_proxy(&app, &light.url, "brain").await;
            let hits = (light.hits().len(), cpu.hits().len());
            assert_eq!((found, hits), (false, asked), "{label}");
        }
    }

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
        assert_eq!(pick_tool_backend(&app).await, Ok(light.lane("brain")));
        assert_eq!(light.paths(), [""; 0], "no lane was asked");
    }

    /// The JSON answer of a route: a GET, or a POST of `body`. A refusal shows its status.
    async fn call(
        app: &Arc<App>,
        routes: axum::Router<Arc<App>>,
        path: &str,
        body: Option<&Value>,
    ) -> Value {
        let method = if body.is_some() { "POST" } else { "GET" };
        let body = body.map_or(String::new(), Value::to_string);
        let request = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body))
            .unwrap();
        let routes = routes.with_state(app.clone());
        let reply = routes.oneshot(request).await.unwrap();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX).await;
        match status {
            200 => json_of(&bytes.unwrap()),
            _ => json!(status),
        }
    }

    async fn a_plain_request_takes_the_card_and_falls_back_once(folder: &Path) {
        const PATH: &str = "/v1/chat/completions";
        let chat = async |app: &Arc<App>, body: &Value| {
            call(app, crate::routing::chat::router(), PATH, Some(body)).await
        };
        let light = Node::serving("127.0.0.1", "brain").await;
        let card = Node::serving("127.0.0.1", "big").await;
        let proof = receipt(&card.url, "big").to_string();
        std::fs::write(folder.join("primary.json"), proof).unwrap();
        let toml = ai("auto", folder).replacen("[ai]", "[ai]\nagent_model = 'public'", 1);
        let new = |more: &[(&str, &str)]| {
            let mut env = vec![
                ("MIOS_AGENT_PIPE_BACKEND_LIGHT", "1"),
                ("MIOS_AI_MODEL", "brain"),
                ("MIOS_AGENT_PIPE_BACKEND_KEY", "floor-secret"),
            ];
            env.extend(more);
            app_of(&light, &card, &toml, &env)
        };
        let body = json!({"model": "public", "messages": [{"role": "user", "content": "Hello"}],
            "tool_choice": "none", "max_tokens": 8, "stop": ["END"], "store": false});
        let own = "Bearer gpu-secret";
        let (attached, named) = (
            ("MIOS_GPU_STATE", "VM_ATTACHED"),
            ("MIOS_AGENT_PIPE_BACKEND", light.url.as_str()),
        );
        // Each row: whether the card asks for its key and MiOS has it, the model the card lists, the status of its
        // answer, the setting, the model asked for; then how many requests go to the card and to the light lane, and
        // whether the card is probed.
        for row in [
            "ready:                  open   -   big   200 -        public 1 0 probed",
            "protected:              locked key big   200 -        public 1 0 probed",
            "protected and failing:  locked key big   503 -        public 1 1 probed",
            "no key for the card:    locked -   big   200 -        public 0 1 probed",
            "another model:          open   -   other 200 -        public 0 1 probed",
            "lent to a machine:      open   -   big   200 attached public 0 1 unasked",
            "failing:                open   -   big   503 -        public 1 1 probed",
            "the caller's own model: open   -   big   200 -        brain  0 1 unasked",
            "a named backend:        open   -   big   200 named    public 0 1 unasked",
        ] {
            let (label, columns) = row.split_once(':').unwrap();
            let columns: Vec<&str> = columns.split_whitespace().collect();
            let [lock, key, lists, status, setting, model, to_card, to_light, probed] = columns[..]
            else {
                panic!("{row}");
            };
            let asks = if lock == "locked" { own } else { "" };
            let has = if key == "key" { own } else { "" };
            let env = match setting {
                "attached" => vec![attached],
                "named" => vec![named],
                _ => vec![],
            };
            let status = status.parse().unwrap();
            let probed = probed == "probed";
            *held(&card.key) = asks;
            card.say("/v1/models", 200, json!({"data": [{"id": lists}]}));
            let ready =
                json!({"choices": [{"message": {"role": "assistant", "content": "READY"}}]});
            card.say(PATH, status, ready);
            let app = new(&env);
            if !has.is_empty() {
                hold_key(&app, &card, has);
            }
            let reply = chat(&app, &changed(&body, "model", json!(model))).await;
            assert_eq!(
                reply["choices"][0]["message"]["content"], "READY",
                "{label}"
            );
            for (node, count, key, serves) in [
                (&card, to_card, has, "big"),
                (&light, to_light, "Bearer floor-secret", "brain"),
            ] {
                let (posts, probes): (Vec<Hit>, Vec<Hit>) =
                    node.hits().into_iter().partition(|hit| hit.path == PATH);
                assert_eq!(posts.len().to_string(), count, "{label}: {serves}");
                assert!(
                    posts.iter().all(|hit| hit.auth == key),
                    "{label}: {posts:?}"
                );
                for Hit { body, .. } in &posts {
                    let sent = json!([
                        body["model"],
                        body["max_tokens"],
                        body["stop"],
                        body["store"]
                    ]);
                    assert_eq!(sent, json!([serves, 8, ["END"], false]), "{label}");
                }
                if serves == "big" {
                    assert_eq!(!probes.is_empty(), probed, "{label}");
                    assert!(
                        probes.iter().all(|hit| hit.auth == has),
                        "{label}: {probes:?}"
                    );
                } else if !probed {
                    assert_eq!(probes.len(), 0, "{label}: one request in all");
                }
            }
        }
        let app = new(&[]);
        let settings = app.part::<Config>();
        let (url, model) = (&settings.backend, &settings.backend_model);
        let stage = pick_inference_backend(&app, url, model, &[], &[], false).await;
        assert_eq!(stage, Ok(card.lane("big")), "a stage takes the card too");

        // A caller that leaves during the probe frees its place among the unattended turns, of which one may run.
        let app = new(&[("MIOS_BUDGET_AUTO_MAX_INFLIGHT", "1")]);
        let unattended = changed(&body, "metadata", json!({"mios_autonomous": true}));
        card.say("/v1/models", 0, json!({}));
        card.hits();
        let turn = {
            let (app, body) = (app.clone(), unattended.clone());
            tokio::spawn(async move {
                call(&app, crate::routing::chat::router(), PATH, Some(&body)).await
            })
        };
        let entered = async {
            while card.hits().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .unwrap();
        assert_eq!(
            chat(&app, &unattended).await,
            429,
            "the first one still runs"
        );
        turn.abort();
        assert!(turn.await.unwrap_err().is_cancelled());
        card.say("/v1/models", 200, json!({"data": [{"id": "big"}]}));
        let reply = chat(&app, &unattended).await;
        assert_eq!(reply["choices"][0]["message"]["content"], "READY");
    }

    #[tokio::test]
    async fn a_request_goes_where_it_was_sent_or_to_the_best_lane() {
        a_stage_keeps_what_it_was_given_unless_it_is_the_default().await;
        a_model_that_only_the_processor_serves_goes_straight_to_it().await;
        a_shared_pool_without_a_lease_is_an_error_and_not_another_lane().await;
        if let Some(folder) = protected_folder() {
            a_plain_request_takes_the_card_and_falls_back_once(folder.path()).await;
        }
    }
}
