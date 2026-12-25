// AI-hint: Client side of agent-to-agent federation: finds and probes peer agents, keeps their state, and sends them messages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_client.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::{
    app::{App, Part},
    federation::{
        a2a::{self, A2a},
        payload_negotiation as pn,
    },
    http, info,
    kernel::config::{self, env_set, env_str, toml_section},
    py,
    reputation::PeerReputation,
    routing::{agentreg::AgentRegistry, jsonsalvage::loads_lenient, toolsurface},
    server::settings::Settings,
    transport::mcp_transport::mcp_render_headers,
    warning,
};
use futures_util::future::{join_all, BoxFuture};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

const SEND_TIMEOUT_S: f64 = 120.0;
const PROBE_TIMEOUT_S: f64 = 10.0;
const DISCOVER_TIMEOUT_S: f64 = 5.0;

/// server.py's `_A2A_PEERS`, `_A2A_PEER_SKILLS` and `_A2A_PEERS_LOCK`: `app.part::<A2aPeers>().lock()`.
#[derive(Default)]
pub struct A2aPeers(Mutex<PeerTable>);

#[derive(Default)]
pub struct PeerTable {
    /// Peer id to its state: `url`, `status` (`ready` once probed), `card`, `skills`, ...
    /// A peer learned by gossip has only `url`, `status` and `heartbeat`.
    pub peers: Map<String, Value>,
    /// Each skill id with the ids of the peers that declare it, in the order they were found.
    pub skills: Vec<(String, Vec<String>)>,
}

impl Part for A2aPeers {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl A2aPeers {
    /// Not to be held across an `.await`.
    pub fn lock(&self) -> MutexGuard<'_, PeerTable> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn switched_on(app: &App, env: &str) -> bool {
    matches!(
        env_str(app, env, "").trim().to_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

/// `a or b`
fn either<'v>(first: &'v Value, second: &'v Value) -> &'v Value {
    if py::truthy(first) {
        first
    } else {
        second
    }
}

/// This node under a loopback name, which would send its own requests back to itself.
fn self_peer_url(port: u16, url: &str) -> bool {
    let url = url.to_lowercase();
    url.contains(&format!(":{port}"))
        && ["127.0.0.1", "localhost", "://[::1]", "0.0.0.0"]
            .iter()
            .any(|host| url.contains(host))
}

/// The peer's own headers with their variables filled in, plus these defaults.
fn headers_for(app: &Arc<App>, template: &Value, defaults: &[&str]) -> Vec<(String, String)> {
    let mut headers = mcp_render_headers(app, template);
    for name in defaults {
        if !headers
            .iter()
            .any(|(have, _)| have.eq_ignore_ascii_case(name))
        {
            headers.push((name.to_string(), "application/json".into()));
        }
    }
    headers
}

/// The status and the whole body.
async fn fetch(request: http::Request) -> Result<(u16, Vec<u8>), http::Error> {
    let reply = request.send().await?;
    Ok((reply.status, reply.bytes().await?))
}

/// A card as JSON. The digits of a whole number beyond 64 bits stay, as text: they may be an id.
fn read_card(body: &[u8]) -> Option<Value> {
    let mut kept = py::Kept::numbers(body).ok()?;
    let card = kept.value.take();
    Some(kept.plain(card))
}

/// The peer's agent card, from the first of the known paths that serves one.
async fn fetch_card(
    app: &Arc<App>,
    url: &str,
    template: &Value,
    timeout_s: f64,
) -> Result<Map<String, Value>, Value> {
    let headers = headers_for(app, template, &["Accept"]);
    let mut last = String::new();
    for path in [
        "/.well-known/agent-card.json",
        "/.well-known/agent.json",
        "/v1/agent-card",
    ] {
        let at = format!("{}{path}", url.trim_end_matches('/'));
        let request = http::get(&at).headers(headers.clone()).timeout(timeout_s);
        last = match fetch(request).await {
            Err(why) => format!("http error at {at}: {why}"),
            Ok((200, body)) => match read_card(&body) {
                Some(Value::Object(mut card)) => {
                    if let Some(error) = card.get("error").filter(|error| py::truthy(error)) {
                        return Err(error.clone());
                    }
                    card.insert("_fetched_from".into(), at.into());
                    return Ok(card);
                }
                Some(_) => format!("card not an object at {at}"),
                None => format!("non-JSON card at {at}"),
            },
            Ok((status, _)) => format!("{status} at {at}"),
        };
    }
    Err(last.into())
}

/// The words that mark a model's kind: the variable, else `[routing].<key>`, else `default`.
fn model_words(app: &App, env: &str, key: &str, default: &[&str]) -> Vec<String> {
    let table = toml_section(app, "routing");
    let set = env_set(app, env).map_or_else(|| table[key].clone(), Value::String);
    match &set {
        Value::String(text) if !text.is_empty() => text
            .split(',')
            .map(str::trim)
            .filter(|word| !word.is_empty())
            .map(String::from)
            .collect(),
        Value::Array(words) if !words.is_empty() => words.iter().map(py::str).collect(),
        _ => default.iter().map(ToString::to_string).collect(),
    }
}

/// A card made up from `/v1/models`, for a model server that has none.
async fn fetch_models_card(
    app: &Arc<App>,
    url: &str,
    template: &Value,
) -> Option<Map<String, Value>> {
    let at = format!("{}/v1/models", url.trim_end_matches('/'));
    let request = http::get(&at)
        .headers(headers_for(app, template, &["Accept"]))
        .timeout(PROBE_TIMEOUT_S);
    let (200, body) = fetch(request).await.ok()? else {
        return None;
    };
    let reply = a2a::parse_json(&body)?;
    let ids: Vec<String> = reply
        .get("data")?
        .as_array()
        .into_iter()
        .flatten()
        .map(|model| py::str_or_empty(&model["id"]).to_lowercase())
        .filter(|id| !id.is_empty())
        .collect();
    let embed = model_words(
        app,
        "MIOS_ROUTING_MODEL_MODALITIES_EMBEDDINGS",
        "model_modalities_embeddings",
        &["embed", "bert", "text-embedding", "bge"],
    );
    let image = model_words(
        app,
        "MIOS_ROUTING_MODEL_MODALITIES_IMAGE",
        "model_modalities_image",
        &["diffuse", "flux", "dall", "midjourney", "sd"],
    );
    let (mut has_text, mut has_embed, mut has_image) = (ids.is_empty(), false, false);
    for id in &ids {
        let is = |words: &[String]| words.iter().any(|word| id.contains(word.as_str()));
        if is(&embed) {
            has_embed = true;
        } else if is(&image) {
            has_image = true;
        } else {
            has_text = true;
        }
    }
    let skills: Vec<Value> = [
        (
            has_text,
            "text-generation",
            "Text Generation",
            "Generative text generation and reasoning capabilities",
        ),
        (
            has_embed,
            "embeddings",
            "Embeddings",
            "Vector embedding generation",
        ),
        (
            has_image,
            "image-generation",
            "Image Generation",
            "Image generation and styling capabilities",
        ),
    ]
    .into_iter()
    .filter(|(has, ..)| *has)
    .map(|(_, id, name, about)| json!({"id": id, "name": name, "description": about}))
    .collect();
    let host = url.split_once("//").map_or(url, |(_, rest)| rest);
    let card = json!({
        "name": host.split(':').next(),
        "provider": {"organization": "Cardless"},
        "version": "0.3.0",
        "protocolVersion": "0.3.0",
        "skills": skills,
        "_cardless": true,
        "_fetched_from": at,
    });
    card.as_object().cloned()
}

/// The base URLs of the machines that are online in the private network, on `port`.
async fn tailnet_urls(app: &App, port: i64) -> Result<Vec<String>, String> {
    let status = tokio::process::Command::new("tailscale")
        .args(["status", "--json"])
        .envs(app.env())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(6), status)
        .await
        .map_err(|_| "timed out".to_owned())?
        .map_err(|e| e.to_string())?;
    let data = loads_lenient(&String::from_utf8_lossy(&out.stdout)).unwrap_or_default();
    let peers = data["Peer"].as_object();
    Ok(peers
        .into_iter()
        .flat_map(Map::values)
        .filter(|peer| py::truthy(&peer["Online"]))
        .map(|peer| &peer["TailscaleIPs"][0])
        .filter(|ip| py::truthy(ip))
        .map(|ip| format!("http://{}:{port}", py::str(ip)))
        .collect())
}

async fn tailnet_candidates(app: &App, own_port: u16) -> Vec<String> {
    let port = env_set(app, "MIOS_A2A_DISCOVER_PORT").map_or_else(
        || toml_section(app, "a2a")["discover_port"].clone(),
        Value::String,
    );
    let port = Some(port)
        .filter(py::truthy)
        .and_then(|port| py::int(&port))
        .unwrap_or(own_port.into());
    let mut urls: Vec<String> = env_str(app, "MIOS_A2A_DISCOVER_URLS", "")
        .split(',')
        .map(|url| url.trim().trim_end_matches('/').to_owned())
        .filter(|url| !url.is_empty())
        .collect();
    // No tailscale here is normal.
    urls.extend(tailnet_urls(app, port).await.unwrap_or_default());
    let mut seen = HashSet::new();
    urls.retain(|url| seen.insert(url.clone()));
    urls
}

/// `type(value).__name__`
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// The peers of every registry file, without this node itself. A missing file or one that is not JSON is passed over;
/// one of the wrong shape is an error in the Python's words, and no peer is read at all.
async fn load_peers(app: &App, own_port: u16) -> Result<Vec<Value>, String> {
    let mut by_id = Map::new();
    for path in &app.part::<Settings>().a2a_peer_registry_paths {
        let Ok(raw) = tokio::fs::read(path).await else {
            continue;
        };
        let text = py::utf8(&raw).map_err(|why| format!("UnicodeDecodeError: {why}"))?;
        let Ok(file) = py::loads(text) else {
            continue;
        };
        if py::truthy(&file) && !file.is_object() {
            let kind = type_name(&file);
            return Err(format!(
                "AttributeError: '{kind}' object has no attribute 'get'"
            ));
        }
        // The Python also walks a text or a table, and finds no peer in it.
        let listed = &file["peers"];
        if py::truthy(listed) && (listed.is_number() || listed.is_boolean()) {
            let kind = type_name(listed);
            return Err(format!("TypeError: '{kind}' object is not iterable"));
        }
        for peer in file["peers"].as_array().into_iter().flatten() {
            let id = peer_id(peer);
            if id.is_empty() {
                continue;
            }
            let url = py::str_or_empty(&peer["url"]);
            if self_peer_url(own_port, &url) {
                info!(
                    "a2a: excluding self-peer {} ({url}) -- local orchestrator, would self-loop",
                    py::repr_str(&id)
                );
                continue;
            }
            by_id.insert(id, peer.clone());
        }
    }
    Ok(by_id.into_iter().map(|(_, peer)| peer).collect())
}

fn peer_id(cfg: &Value) -> String {
    let id = py::str_or_empty(either(&cfg["id"], &cfg["peer_id"]));
    py::strip(&id).to_owned()
}

/// Fetches one peer's card and lists what it can do. A failure is kept in the peer's state.
async fn probe_peer(app: &Arc<App>, cfg: &Value) {
    let id = peer_id(cfg);
    if id.is_empty() {
        return;
    }
    let url = either(&cfg["url"], &cfg["base_url"]);
    if py::truthy(url) && !url.is_string() {
        return warning!("a2a client: the url of {id} is not text, peer left out");
    }
    let url = url.as_str().unwrap_or_default().trim_end_matches('/');
    let headers = Some(cfg["headers"].clone())
        .filter(py::truthy)
        .unwrap_or_else(|| json!({}));
    let mut state = json!({
        "id": id,
        "url": url,
        "status": "connecting",
        "label": either(&cfg["label"], &json!(id)),
        "card": null,
        "skills": [],
        "headers_template": headers,
    });
    let peers = app.part::<A2aPeers>();
    // A reload that dropped this peer meanwhile must not get it back, so later steps only update.
    let publish = |state: Value| {
        if let Some(held) = peers.lock().peers.get_mut(&id) {
            *held = state;
        }
    };
    peers.lock().peers.insert(id.clone(), state.clone());

    if !cfg.get("enabled").is_none_or(py::truthy) {
        state["status"] = "disabled".into();
        return publish(state);
    }
    if url.is_empty() {
        state["status"] = "config-error".into();
        state["error"] = "missing url".into();
        return publish(state);
    }
    if !headers.is_object() {
        state["status"] = "card-fetch-failed".into();
        state["error"] = "headers is not a table".into();
        return publish(state);
    }
    let card = match fetch_card(app, url, &headers, PROBE_TIMEOUT_S).await {
        Ok(card) => card,
        Err(why) => match fetch_models_card(app, url, &headers).await {
            Some(card) => card,
            None => {
                warning!(
                    "a2a client: card fetch and models probe failed for {id}: {}",
                    py::str(&why)
                );
                state["status"] = "card-fetch-failed".into();
                state["error"] = why;
                return publish(state);
            }
        },
    };
    let card = Value::Object(card);
    let interfaces = card["supportedInterfaces"].as_array();
    let protocol = std::iter::once(&card["protocolVersion"])
        .chain(
            interfaces
                .into_iter()
                .flatten()
                .map(|i| &i["protocolVersion"]),
        )
        .find(|version| py::truthy(version))
        .cloned()
        .unwrap_or_default();
    let skills: Vec<Value> = card["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|skill| py::truthy(&skill["id"]))
        .map(|skill| {
            json!({
                "id": py::str(&skill["id"]),
                "name": skill["name"],
                "description": skill["description"],
                "tags": either(&skill["tags"], &json!([])),
            })
        })
        .collect();
    let skill_ids: Vec<String> = skills.iter().map(|skill| py::str(&skill["id"])).collect();
    let profile = pn::peer_reasoning_profile(&card);
    let frames = app.part::<A2a>().payload_semantic_frame;
    state["status"] = "ready".into();
    state["protocolVersion"] = protocol.clone();
    state["agent_name"] = card["name"].clone();
    state["payload_format"] = pn::negotiate(&card, frames).into();
    state["reasoning_profile"] = json!(profile);
    state["skills"] = json!(skills);
    state["card"] = card;
    publish(state);
    {
        let index = &mut peers.lock().skills;
        for (_, holders) in index.iter_mut() {
            holders.retain(|holder| *holder != id);
        }
        index.retain(|(_, holders)| !holders.is_empty());
        for skill in &skill_ids {
            match index.iter_mut().find(|(have, _)| have == skill) {
                Some((_, holders)) => holders.push(id.clone()),
                None => index.push((skill.clone(), vec![id.clone()])),
            }
        }
    }

    let settings = app.part::<Settings>();
    let mut agent = json!({
        "endpoint": "",
        "model": id,
        "role": "general",
        "default": false,
        "lane": "remote",
        "fanout": settings.a2a_council && id.to_lowercase() != settings.a2a_self_id,
        "a2a_peer_id": id,
        "research_only": false,
        "engines": {},
        "strengths": skill_ids,
    });
    if let Some(profile) = profile {
        agent["reasoning_profile"] = profile;
    }
    if settings.route_on_card_skills && !skills.is_empty() {
        agent["card_skills"] = json!(skills);
    }
    app.part::<AgentRegistry>()
        .insert(&format!("a2a:{id}"), agent);
    toolsurface::invalidate_worker_cache(app);
    info!(
        "a2a client: {id} ready ({} skills, protocol {})",
        skill_ids.len(),
        py::str(&protocol)
    );
}

/// Peers that nobody listed but that serve a card, when discovery is switched on.
async fn autodiscover_peers(app: &Arc<App>, own_port: u16, known: &HashSet<String>) -> Vec<Value> {
    if !switched_on(app, "MIOS_A2A_TAILNET_DISCOVER") {
        return Vec::new();
    }
    let mut urls = tailnet_candidates(app, own_port).await;
    urls.retain(|url| !known.contains(url));
    if urls.is_empty() {
        return Vec::new();
    }
    info!(
        "a2a autodiscover: probing {} tailnet candidate(s)",
        urls.len()
    );
    let found = join_all(urls.iter().map(|url| async move {
        let card = fetch_card(app, url, &json!({}), DISCOVER_TIMEOUT_S).await;
        let card = Value::Object(card.ok()?);
        let name = py::str_or_empty(either(&card["name"], &card["agent_name"]));
        let mut id = py::strip(&py::str_or_empty(&card["id"])).to_owned();
        if id.is_empty() {
            let host = url.split_once("//").map_or(url.as_str(), |(_, rest)| rest);
            id = format!("auto-{}", host.replace(':', "-").replace('/', ""));
        }
        let name = py::strip(&name);
        let label = if name.is_empty() { &id } else { name };
        Some(json!({"id": id, "url": url, "label": label, "_autodiscovered": true}))
    }))
    .await;
    found.into_iter().flatten().collect()
}

/// Reads the peer registry and probes every peer in it; also run again when membership is reloaded. On Err a registry
/// file has the wrong shape and no peer was probed.
pub fn a2a_client_startup<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move {
        if switched_on(app, "MIOS_A2A_CLIENT_DISABLED") {
            info!("a2a client: disabled by env (MIOS_A2A_CLIENT_DISABLED)");
            return Ok(());
        }
        // Without its own port this node could not tell itself from a peer.
        let own_port = match config::agent_pipe_port(app) {
            Ok(port) => port,
            Err(why) => {
                warning!("a2a client: no peers: {why}");
                return Ok(());
            }
        };
        let mut peers = load_peers(app, own_port).await?;
        let known = peers
            .iter()
            .map(|peer| {
                let url = py::str_or_empty(&peer["url"]);
                url.trim_end_matches('/').to_owned()
            })
            .collect();
        let found = autodiscover_peers(app, own_port, &known).await;
        if !found.is_empty() {
            info!("a2a autodiscover: +{} tailnet peer(s)", found.len());
        }
        let (listed, discovered) = (peers.len(), found.len());
        peers.extend(found);
        if peers.is_empty() {
            info!("a2a client: registry empty + no tailnet peers discovered");
            return Ok(());
        }
        info!(
            "a2a client: probing {} peer(s) ({listed} registry + {discovered} discovered)",
            peers.len()
        );
        join_all(peers.iter().map(|peer| probe_peer(app, peer))).await;
        Ok(())
    })
}

struct Reply {
    value: Value,
    /// What the marks in `value` stand for, when a peer sent it.
    kept: Option<py::Kept>,
    /// The peer could not take this payload's shape: the same request as text may work.
    refused_shape: bool,
}

impl Reply {
    fn failed(&self) -> bool {
        py::truthy(&self.value["error"])
    }
}

/// One `message/send` round trip. What is signed is always the text the receiver will read.
async fn post_message(
    app: &Arc<App>,
    peer_id: &str,
    url: &str,
    headers: &[(String, String)],
    text: &str,
    context_id: Option<&str>,
    frame: Option<&Value>,
) -> Reply {
    let signed = frame.map_or_else(|| text.to_owned(), pn::render_frame);
    let part = frame.map_or_else(
        || json!({"text": signed, "mediaType": pn::TEXT_MEDIA_TYPE}),
        pn::frame_part,
    );
    let mut message = json!({
        "role": "ROLE_USER",
        "messageId": py::uuid_hex(),
        "parts": [part],
    });
    if frame.is_some() {
        message["extensions"] = json!([pn::SEMANTIC_FRAME_EXTENSION_URI]);
    }
    if let Some(id) = context_id.filter(|id| !id.is_empty()) {
        message["contextId"] = id.into();
    }
    if let Some(principal) = a2a::a2a_principal_metadata(app, &signed, peer_id, context_id) {
        message["metadata"] = json!({"mios_principal": principal});
    }
    let mut params = json!({"message": message});
    if frame.is_some() {
        params["configuration"] = pn::frame_configuration();
    }
    let body = json!({
        "jsonrpc": "2.0",
        "id": (py::now() * 1000.0) as i64 & 0x7FFF_FFFF,
        "method": "message/send",
        "params": params,
    });
    let request = http::Request::new("POST", url)
        .body(body.to_string())
        .headers(headers.to_vec())
        .timeout(SEND_TIMEOUT_S);
    let failed = |error: String| Reply {
        value: json!({"error": error, "peer_id": peer_id}),
        kept: None,
        refused_shape: false,
    };
    let (status, body) = match fetch(request).await {
        Ok(reply) => reply,
        Err(why) => return failed(format!("http error: {why}")),
    };
    if status != 200 {
        let said = String::from_utf8_lossy(&body);
        return Reply {
            refused_shape: pn::should_fallback(None, Some(status)),
            ..failed(format!("status {status}: {}", py::head(&said, 200)))
        };
    }
    let kept = match py::Kept::numbers(&body) {
        Ok(kept) if kept.value.is_object() => kept,
        Ok(_) => return failed("non-object response".into()),
        Err(_) => return failed("non-JSON response".into()),
    };
    let reply = &kept.value;
    let error = &reply["error"];
    if py::truthy(error) {
        return Reply {
            value: json!({
                "error": either(&error["message"], &json!("rpc error")),
                "code": error["code"],
                "peer_id": peer_id,
            }),
            refused_shape: pn::should_fallback(error.get("code"), None),
            kept: Some(kept),
        };
    }
    let result = &reply["result"];
    let mut value = if result.is_object() {
        either(&result["task"], either(&result["message"], result)).clone()
    } else {
        json!({})
    };
    // The Python keeps its own mark for "resend as text" in this object, so it also obeys a peer's.
    let mark = value
        .as_object_mut()
        .and_then(|v| v.shift_remove("_fallback"));
    Reply {
        refused_shape: mark.is_some_and(|mark| py::truthy(&mark)) && py::truthy(&value["error"]),
        value,
        kept: Some(kept),
    }
}

/// The peer's task or message object, or `{"error": ...}`. A whole number beyond 64 bits is the text of its digits.
pub fn a2a_send_message_to_peer<'a>(
    app: &'a Arc<App>,
    peer_id: &'a str,
    text: &'a str,
    context_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        match send_to_peer(app, peer_id, text, context_id).await {
            (value, Some(kept)) => kept.plain(value),
            (value, None) => value,
        }
    })
}

/// `a2a_send_message_to_peer`, with what puts the numbers back in the text of the value.
///
/// A peer that negotiated semantic frames gets one. If it refuses the shape after all, the same
/// request goes out once more as text, and the peer stays on text until its next probe.
pub(super) fn send_to_peer<'a>(
    app: &'a Arc<App>,
    peer_id: &'a str,
    text: &'a str,
    context_id: Option<&'a str>,
) -> BoxFuture<'a, (Value, Option<py::Kept>)> {
    Box::pin(async move {
        let peers = app.part::<A2aPeers>();
        let peer = peers.lock().peers.get(peer_id).cloned();
        let Some(peer) = peer.filter(py::truthy) else {
            let why = format!("unknown A2A peer: {peer_id}");
            return (json!({"error": why}), None);
        };
        if peer["status"] != "ready" {
            let status = py::str(&peer["status"]);
            let why = format!("peer {peer_id} not ready ({status})");
            return (json!({"error": why}), None);
        }
        let url = py::str_or_empty(&peer["url"]);
        let url = format!("{}/a2a", url.trim_end_matches('/'));
        let headers = headers_for(app, &peer["headers_template"], &["Content-Type", "Accept"]);
        let frame = (peer["payload_format"] == pn::FORMAT_SEMANTIC_FRAME)
            .then(|| pn::request_frame(text, peer["reasoning_profile"].get("maxOutputTokens")));
        let send = |text, frame| {
            let (app, url, headers) = (app, &url, &headers);
            async move { post_message(app, peer_id, url, headers, text, context_id, frame).await }
        };
        let mut reply = send(text, frame.as_ref()).await;
        if frame.is_some() && reply.refused_shape {
            let error = &reply.value["error"];
            let kept = reply.kept.as_ref();
            let reason = kept.map_or_else(|| py::str(error), |kept| kept.str(error));
            let reason = py::head(&reason, 200);
            warning!(
                "a2a client: {peer_id} rejected the semantic frame ({reason}) -- falling back to text"
            );
            if let Some(held) = peers.lock().peers.get_mut(peer_id) {
                held["payload_format"] = pn::FORMAT_TEXT.into();
                held["payload_fallback"] = reason.into();
            }
            let rendered = frame.as_ref().map(pn::render_frame).unwrap_or_default();
            let text = if rendered.is_empty() { text } else { &rendered };
            reply = send(text, None).await;
        }
        app.part::<PeerReputation>()
            .record(peer_id, !reply.failed());
        (reply.value, reply.kept)
    })
}

/// The reply text in what `a2a_send_message_to_peer` returned; empty for an error.
pub fn a2a_extract_text(env: &Value) -> String {
    if py::truthy(&env["error"]) {
        return String::new();
    }
    let text_of = |holder: &Value| {
        let parts = holder["parts"].as_array().into_iter().flatten();
        let text: String = parts
            .map(|part| {
                pn::frame_from_part(part)
                    .map_or_else(|| py::str_or_empty(&part["text"]), pn::render_frame)
            })
            .collect();
        text.trim().to_owned()
    };
    let artifacts = env["artifacts"].as_array().into_iter().flatten();
    artifacts
        .map(text_of)
        .find(|text| !text.is_empty())
        .unwrap_or_else(|| text_of(either(&env["status"]["message"], &env["message"])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::{HeaderMap, Method, StatusCode, Uri},
        Router,
    };
    use std::os::unix::fs::PermissionsExt;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    /// `/one` is an agent that declares frames but refuses them, `/bare` a model server without a
    /// card, everything else is no agent at all.
    async fn answer(
        State(seen): State<Seen>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: String,
    ) -> (StatusCode, String) {
        let path = uri.path();
        if method == Method::GET {
            let key = headers.get("x-key").map(|key| key.to_str().unwrap());
            seen.lock().unwrap().push((path.into(), json!(key)));
            let card = json!({
                "name": "One",
                "supportedInterfaces": [{"protocolVersion": "1.0"}],
                "capabilities": {"extensions": [
                    {"uri": pn::SEMANTIC_FRAME_EXTENSION_URI,
                     "params": {"mediaType": pn::SEMANTIC_FRAME_MEDIA_TYPE, "version": 1}},
                    {"uri": pn::REASONING_PROFILE_EXTENSION_URI,
                     "params": {"effort": "high", "max_output_tokens": 512}},
                ]},
                "skills": [{"id": "plan", "name": "Plan", "tags": ["t"]}, {"name": "no id"}, {"id": 7}],
            });
            let models = json!({"data": [
                {"id": "Llama-3-8b"}, {"id": "bge-large"}, {"id": "flux-1"}, {"x": 1},
            ]});
            return match path {
                "/one/.well-known/agent.json" => (StatusCode::OK, card.to_string()),
                "/bare/v1/models" => (StatusCode::OK, models.to_string()),
                "/bad/v1/agent-card" => (StatusCode::OK, "nope".into()),
                _ => (StatusCode::NOT_FOUND, "{}".into()),
            };
        }
        assert_eq!(headers["content-type"], "application/json");
        let body: Value = serde_json::from_str(&body).unwrap();
        let params = body["params"].clone();
        seen.lock().unwrap().push((path.into(), params.clone()));
        let part = &params["message"]["parts"][0];
        let reply = match part["text"].as_str() {
            None if part["data"]["g"] == "kept" => json!({"result": {"b": 2, "_fallback": true}}),
            None if part["data"]["g"] == "mark" => {
                json!({"result": {"error": "own words", "_fallback": true}})
            }
            None => json!({"error": {"code": -32602, "message": "no frames"}}),
            Some("boom") => {
                return (StatusCode::INTERNAL_SERVER_ERROR, "\u{e9}".repeat(300));
            }
            Some("odd") => json!([1]),
            Some("junk") => return (StatusCode::OK, "x".into()),
            Some("mark") => {
                return (
                    StatusCode::OK,
                    "\u{feff}{\"result\":{\"b\":1,\"_fallback\":true}}".into(),
                )
            }
            Some("auth") => json!({"error": {"code": -32001, "message": ""}}),
            Some(_) => json!({"result": {"task": {"id": "t1"}}}),
        };
        (StatusCode::OK, reply.to_string())
    }

    async fn network() -> (String, Seen) {
        let seen = Seen::default();
        let service = Router::new().fallback(answer).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, service).await });
        (at, seen)
    }

    const CONFIG: &str = "[a2a]\npayload_semantic_frame = true\n[ports]\nagent_pipe = 1\n";

    /// An App whose registry files hold these texts, lowest first.
    fn node(files: &[String], env: &[(&str, &str)]) -> (Arc<App>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut registry_paths = vec![dir.path().join("missing.json")];
        for (at, text) in files.iter().enumerate() {
            let path = dir.path().join(format!("{at}.json"));
            std::fs::write(&path, text).unwrap();
            registry_paths.push(path);
        }
        // Without a signature the messages below stay comparable.
        let env = [&[("MIOS_PASSPORT_ENABLE", "false")], env].concat();
        let app = App::for_test(CONFIG, &env);
        let mut settings = Settings::build(&app);
        settings.a2a_council = true;
        settings.a2a_self_id = "bare".into();
        settings.route_on_card_skills = true;
        settings.a2a_peer_registry_paths = registry_paths;
        assert!(app.preset(settings));
        (app, dir)
    }

    fn registry(at: &str) -> Vec<String> {
        vec![
            json!({"peers": [
                {"id": "one", "url": "http://old"},
                {"id": "self", "url": "http://LOCALHOST:1/x"},
                {"id": "off", "url": at, "enabled": false},
            ]})
            .to_string(),
            "not json".into(),
            json!({"peers": [
                {"peer_id": "\u{1c} one ", "base_url": format!("{at}/one/"),
                 "headers": {"X-Key": "k-${KEY}"}, "label": "L"},
                {"id": "bare", "url": format!("{at}/bare")},
                {"id": "bad", "url": format!("{at}/bad")},
                {"id": "nokey", "url": format!("{at}/one"), "headers": {"X-Key": "k ${UNSET}"}},
                {"id": "nohead", "url": format!("{at}/one"), "headers": ["X-Key"]},
                {"id": "nourl"},
                {"id": "notext", "url": 5, "base_url": at},
                {"url": "x"},
                3,
                "NaN",
            ]})
            .to_string()
            // Python reads this too, and so must not lose the file here.
            .replace("\"NaN\"", "NaN"),
        ]
    }

    // The expected values are what the Python service produced against the same peers.
    #[tokio::test]
    async fn startup_probes_every_listed_peer_and_registers_the_ready_ones() {
        let (at, seen) = network().await;
        let (app, _dir) = node(&registry(&at), &[("KEY", "v")]);
        a2a_client_startup(&app).await.unwrap();
        let held = app.part::<A2aPeers>();
        let table = held.lock();
        let ids: Vec<&String> = table.peers.keys().collect();
        assert_eq!(
            ids,
            ["one", "off", "bare", "bad", "nokey", "nohead", "nourl"]
        );
        for (id, why) in [
            ("nokey", "Illegal value for header X-Key"),
            ("nohead", "headers is not a table"),
        ] {
            assert_eq!(table.peers[id]["status"], "card-fetch-failed");
            assert!(table.peers[id]["error"].as_str().unwrap().ends_with(why));
        }
        let mut one = table.peers["one"].clone();
        assert_eq!(
            one["card"].take()["_fetched_from"],
            format!("{at}/one/.well-known/agent.json")
        );
        let skills = json!([
            {"id": "plan", "name": "Plan", "description": null, "tags": ["t"]},
            {"id": "7", "name": null, "description": null, "tags": []},
        ]);
        let profile = json!({"effort": "high", "style": "balanced", "maxOutputTokens": 512});
        let expected = json!({
            "id": "one", "url": format!("{at}/one"), "status": "ready", "label": "L",
            "card": null, "skills": skills, "headers_template": {"X-Key": "k-${KEY}"},
            "protocolVersion": "1.0", "agent_name": "One",
            "payload_format": "semantic-frame", "reasoning_profile": profile,
        });
        assert_eq!(one.to_string(), expected.to_string());
        let bare = &table.peers["bare"];
        assert_eq!(bare["card"]["name"], "127.0.0.1");
        assert_eq!(bare["protocolVersion"], "0.3.0");
        assert_eq!(bare["payload_format"], "text");
        assert_eq!(bare["reasoning_profile"], Value::Null);
        assert_eq!(table.peers["off"]["status"], "disabled");
        assert_eq!(table.peers["nourl"]["error"], "missing url");
        assert_eq!(table.peers["bad"]["status"], "card-fetch-failed");
        assert_eq!(
            table.peers["bad"]["error"],
            format!("non-JSON card at {at}/bad/v1/agent-card")
        );
        let mut index = table.skills.clone();
        index.sort();
        let holds = |skill: &str, peer: &str| (skill.to_owned(), vec![peer.to_owned()]);
        assert_eq!(
            index,
            [
                holds("7", "one"),
                holds("embeddings", "bare"),
                holds("image-generation", "bare"),
                holds("plan", "one"),
                holds("text-generation", "bare"),
            ]
        );
        drop(table);
        let agents = app.part::<AgentRegistry>();
        assert_eq!(
            agents.get("a2a:one").unwrap().to_string(),
            json!({
                "endpoint": "", "model": "one", "role": "general", "default": false,
                "lane": "remote", "fanout": true, "a2a_peer_id": "one", "research_only": false,
                "engines": {}, "strengths": ["plan", "7"], "reasoning_profile": profile,
                "card_skills": skills,
            })
            .to_string()
        );
        assert_eq!(agents.get("a2a:bare").unwrap()["fanout"], false);
        assert_eq!(agents.get("a2a:bad"), None);
        let seen = seen.lock().unwrap();
        let of_one: Vec<_> = seen
            .iter()
            .filter(|(path, _)| path.starts_with("/one"))
            .collect();
        assert_eq!(of_one.len(), 2);
        assert!(of_one.iter().all(|(_, key)| key == "k-v"));
    }

    #[tokio::test]
    async fn a_second_probe_replaces_a_peers_skills() {
        let (at, _) = network().await;
        let (app, _dir) = node(&[], &[]);
        for _ in 0..2 {
            probe_peer(&app, &json!({"id": "p", "url": format!("{at}/one")})).await;
        }
        let holders = vec!["p".to_owned()];
        assert_eq!(
            app.part::<A2aPeers>().lock().skills,
            [
                ("plan".to_owned(), holders.clone()),
                ("7".to_owned(), holders)
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_frame_is_sent_again_as_text_and_failures_count_against_the_peer() {
        let (at, seen) = network().await;
        let (app, _dir) = node(&registry(&at), &[]);
        a2a_client_startup(&app).await.unwrap();
        seen.lock().unwrap().clear();
        let send = |peer, text, context| a2a_send_message_to_peer(&app, peer, text, context);
        assert_eq!(
            send("one", "hi there", Some("ctx")).await,
            json!({"id": "t1"})
        );
        assert_eq!(send("one", "again", Some("")).await, json!({"id": "t1"}));
        let mut sent = std::mem::take(&mut *seen.lock().unwrap());
        for (path, params) in &mut sent {
            assert_eq!(path, "/one/a2a");
            let id = params["message"].as_object_mut().unwrap();
            assert_eq!(
                id.insert("messageId".into(), "".into())
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .len(),
                32
            );
        }
        let sent: Vec<String> = sent.iter().map(|(_, params)| params.to_string()).collect();
        let text = |text| json!([{"text": text, "mediaType": "text/plain"}]);
        assert_eq!(
            sent,
            [
                json!({
                    "message": {
                        "role": "ROLE_USER", "messageId": "",
                        "parts": [{
                            "data": {"v": 1, "k": "req", "g": "hi there", "o": {"max_tokens": 512}},
                            "mediaType": "application/vnd.mios.semantic-frame+json",
                        }],
                        "extensions": ["urn:mios:a2a:ext:semantic-frame:v1"],
                        "contextId": "ctx",
                    },
                    "configuration": {"acceptedOutputModes": [
                        "application/vnd.mios.semantic-frame+json", "text/plain",
                    ]},
                })
                .to_string(),
                json!({"message": {
                    "role": "ROLE_USER", "messageId": "", "parts": text("hi there"),
                    "contextId": "ctx",
                }})
                .to_string(),
                json!({"message": {
                    "role": "ROLE_USER", "messageId": "", "parts": text("again"),
                }})
                .to_string(),
            ]
        );
        let one = app.part::<A2aPeers>().lock().peers["one"].clone();
        assert_eq!(one["payload_format"], "text");
        assert_eq!(one["payload_fallback"], "no frames");

        let said = format!("status 500: {}", "\u{e9}".repeat(200));
        for (text, error) in [
            ("boom", said.as_str()),
            ("odd", "non-object response"),
            ("junk", "non-JSON response"),
        ] {
            assert_eq!(
                send("bare", text, None).await,
                json!({"error": error, "peer_id": "bare"})
            );
        }
        assert_eq!(send("bare", "mark", None).await, json!({"b": 1}));
        // The peer's own mark on a refused frame also asks for the text.
        app.part::<A2aPeers>().lock().peers["one"]["payload_format"] =
            pn::FORMAT_SEMANTIC_FRAME.into();
        assert_eq!(send("one", "kept", None).await, json!({"b": 2}));
        assert_eq!(send("one", "mark", None).await, json!({"b": 1}));
        assert_eq!(
            send("bare", "auth", None).await,
            json!({"error": "rpc error", "code": -32001, "peer_id": "bare"})
        );
        assert_eq!(
            send("off", "x", None).await,
            json!({"error": "peer off not ready (disabled)"})
        );
        assert_eq!(
            send("zz", "x", None).await,
            json!({"error": "unknown A2A peer: zz"})
        );
        let counts = app.part::<PeerReputation>().rows();
        let counts: Vec<_> = counts
            .iter()
            .map(|row| (row["peer_id"].as_str().unwrap(), &row["ok"], &row["bad"]))
            .collect();
        assert_eq!(
            counts,
            [
                ("bare", &json!(1), &json!(4)),
                ("one", &json!(4), &json!(0))
            ]
        );
    }

    #[tokio::test]
    async fn a_message_vouches_for_the_text_the_receiver_reads() {
        let (at, seen) = network().await;
        let env = [
            ("MIOS_PASSPORT_ENABLE", "true"),
            ("MIOS_PASSPORT_KEY_DIR", "/nonexistent"),
        ];
        let (app, _dir) = node(&registry(&at), &env);
        a2a_client_startup(&app).await.unwrap();
        seen.lock().unwrap().clear();
        a2a_send_message_to_peer(&app, "one", " hi there ", Some("ctx")).await;
        let sent = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(sent.len(), 2);
        for (_, params) in sent {
            let claims = &params["message"]["metadata"]["mios_principal"]["claims"];
            assert_eq!(claims["peer"], "one");
            assert_eq!(claims["context"], "ctx");
            // sha256 of "hi there"
            assert_eq!(
                claims["text_sha256"],
                "9b96a1fe1d548cbbc960cc6a0286668fd74a763667b06366fb2324269fcabaa4"
            );
        }
    }

    #[tokio::test]
    async fn discovery_adds_online_machines_that_serve_a_card() {
        let (at, _) = network().await;
        let bin = tempfile::tempdir().unwrap();
        let stub = bin.path().join("tailscale");
        std::fs::write(
            &stub,
            "#!/bin/sh\n[ \"$*\" = 'status --json' ] || exit 1\necho '{\"Self\": {\"TailscaleIPs\": [\"9.9.9.9\"]}, \"Peer\": {\"a\": {\"Online\": true, \"TailscaleIPs\": [\"127.0.0.2\", \"fd::1\"]}, \"b\": {\"Online\": false, \"TailscaleIPs\": [\"127.0.0.3\"]}, \"c\": {\"Online\": true}}}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let urls = format!("{at}/one/ , {at}/bare,{at}/one");
        let path = bin.path().display().to_string();
        let mut env = vec![
            ("PATH", path.as_str()),
            ("MIOS_A2A_DISCOVER_URLS", urls.as_str()),
            ("MIOS_A2A_DISCOVER_PORT", "2"),
        ];
        let known = HashSet::from([format!("{at}/bare")]);
        let (app, _dir) = node(&[], &env);
        assert_eq!(
            tailnet_candidates(&app, 1).await,
            [
                format!("{at}/one"),
                format!("{at}/bare"),
                "http://127.0.0.2:2".into()
            ]
        );
        assert!(autodiscover_peers(&app, 1, &known).await.is_empty());
        env.push(("MIOS_A2A_TAILNET_DISCOVER", "true"));
        let (app, _dir) = node(&[], &env);
        let id = format!("auto-{}one", at["http://".len()..].replace(':', "-"));
        assert_eq!(
            autodiscover_peers(&app, 1, &known).await,
            [
                json!({"id": id, "url": format!("{at}/one"), "label": "One", "_autodiscovered": true})
            ]
        );
    }

    #[tokio::test]
    async fn nothing_is_probed_when_switched_off_or_without_an_own_port() {
        let (at, seen) = network().await;
        let (app, _dir) = node(&registry(&at), &[("MIOS_A2A_CLIENT_DISABLED", " Yes ")]);
        a2a_client_startup(&app).await.unwrap();
        assert!(app.part::<A2aPeers>().lock().peers.is_empty());
        let app = App::for_test("", &[]);
        a2a_client_startup(&app).await.unwrap();
        assert!(app.part::<A2aPeers>().lock().peers.is_empty());
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn only_a_loopback_name_on_our_own_port_is_ourselves() {
        for own in [
            "http://127.0.0.1:8700",
            "http://LocalHost:8700/v1",
            "http://[::1]:8700",
        ] {
            assert!(self_peer_url(8700, own), "{own}");
        }
        for other in ["http://10.0.0.5:8700", "http://127.0.0.1:9999", ""] {
            assert!(!self_peer_url(8700, other), "{other}");
        }
    }

    #[test]
    fn settings_come_from_the_table_unless_the_environment_has_them() {
        let toml = "[a2a]\ncouncil = true\nself_id = \" Node-A \"\nroute_on_card_skills = false\n";
        let table = App::for_test(toml, &[("HOME", "/h")]).part::<Settings>();
        assert_eq!(
            (
                table.a2a_council,
                table.a2a_self_id.as_str(),
                table.route_on_card_skills
            ),
            (true, "node-a", false)
        );
        assert!(table.a2a_peer_registry_paths[2].starts_with("/h/.config"));
        let env = [
            ("MIOS_A2A_COUNCIL", "off"),
            ("MIOS_A2A_SELF_ID", "B"),
            ("MIOS_A2A_ROUTE_ON_CARD_SKILLS", "on"),
        ];
        let env = App::for_test(toml, &env).part::<Settings>();
        assert_eq!(
            (
                env.a2a_council,
                env.a2a_self_id.as_str(),
                env.route_on_card_skills
            ),
            (false, "b", true)
        );
    }

    #[tokio::test]
    async fn a_registry_file_of_the_wrong_shape_is_named() {
        for (file, why) in [
            (
                "[{}]",
                Some("AttributeError: 'list' object has no attribute 'get'"),
            ),
            (
                "true",
                Some("AttributeError: 'bool' object has no attribute 'get'"),
            ),
            (
                "{\"peers\": 5}",
                Some("TypeError: 'int' object is not iterable"),
            ),
            ("{\"peers\": \"ab\"}", None),
            ("[]", None),
            ("{\"peers\": 0}", None),
            ("nope", None),
        ] {
            let (app, _dir) = node(&[file.into()], &[]);
            let outcome = a2a_client_startup(&app).await;
            assert_eq!(outcome.err().as_deref(), why, "{file}");
        }
    }

    #[test]
    fn reply_text_comes_from_the_first_artifact_that_has_any() {
        for (env, text) in [
            (
                json!({"artifacts": [{"parts": [{"text": " "}]}, {"parts": [{"text": " a"}, 3, {"text": "b "}]}]}),
                "ab",
            ),
            (
                json!({"artifacts": [{"parts": [pn::frame_part(&pn::result_frame("done", true))]}]}),
                "done",
            ),
            (
                json!({"status": {"message": {"parts": [{"text": "from-status"}]}}}),
                "from-status",
            ),
            (json!({"message": {"parts": [{"text": "m"}]}}), "m"),
            (
                json!({"error": "x", "message": {"parts": [{"text": "m"}]}}),
                "",
            ),
            (json!({}), ""),
            (json!(null), ""),
        ] {
            assert_eq!(a2a_extract_text(&env), text, "{env}");
        }
    }
}
