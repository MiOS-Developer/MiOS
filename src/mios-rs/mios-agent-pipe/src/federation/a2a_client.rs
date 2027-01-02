// AI-hint: Client side of agent-to-agent federation: finds and probes peer agents, keeps their state, and sends them messages.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_client.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::{
    app::{App, Part},
    dispatch::on_behalf,
    federation::{
        a2a::{self, A2a},
        a2a_msg::TS_COMPLETED,
        agentcard_sign::verify_sent_card,
        payload_negotiation as pn,
    },
    http,
    identity::principal::passport_load_public,
    info,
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
    borrow::Cow,
    collections::{HashMap, HashSet},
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
    /// `declared` with its numbers, for a peer whose card has whole numbers that a `Value` cannot hold.
    exact: HashMap<String, py::Kept>,
}

impl PeerTable {
    /// What to show of this peer's card (`declared`); a text made of it has to go through `json`.
    pub fn shown(&self, id: &str) -> &Value {
        let peer = self.peers.get(id).unwrap_or(&Value::Null);
        // A peer that was dropped may be back without a card.
        let exact = self.exact.get(id).filter(|_| peer["status"] == "ready");
        exact.map_or(peer, |kept| &kept.value)
    }

    pub fn json(&self, reply: &Value) -> String {
        let kept = self.exact.values();
        kept.fold(reply.to_string(), |text, kept| kept.json(&text))
    }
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

/// A body as text, in the character set its content type names; UTF-8 without one this knows.
fn decoded<'b>(kind: &str, body: &'b [u8]) -> Cow<'b, str> {
    let mut params = kind.split(';').filter_map(|param| param.split_once('='));
    let named = params.find(|(name, _)| name.trim().eq_ignore_ascii_case("charset"));
    let mut name = named.map_or("", |(_, name)| name).to_lowercase();
    name.retain(|c| c.is_ascii_alphanumeric());
    let wide = |body: &[u8], unit: fn([u8; 2]) -> u16| {
        let (pairs, odd) = body.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|pair| unit(*pair)).collect();
        let cut = if odd.is_empty() { "" } else { "\u{fffd}" };
        (String::from_utf16_lossy(&units) + cut).into()
    };
    match (name.as_str(), body) {
        ("latin1" | "l1" | "iso88591" | "88591" | "8859" | "cp819", _) => {
            body.iter().map(|byte| char::from(*byte)).collect()
        }
        ("utf16be", _) | ("utf16", [0xfe, 0xff, ..]) => {
            let mark = if name == "utf16" { 2 } else { 0 };
            wide(&body[mark..], u16::from_be_bytes)
        }
        ("utf16", [0xff, 0xfe, rest @ ..]) => wide(rest, u16::from_le_bytes),
        ("utf16" | "utf16le", _) => wide(body, u16::from_le_bytes),
        _ => String::from_utf8_lossy(body),
    }
}

/// The peer's agent card, from the first of the known paths that serves one: as an ordinary value, in which a whole
/// number beyond 64 bits is the text of its digits because it may be an id, and as it was sent.
async fn fetch_card(
    app: &Arc<App>,
    url: &str,
    template: &Value,
    timeout_s: f64,
) -> Result<(Value, py::Kept), Value> {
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
            Ok((200, body)) => match py::Kept::whole(&body) {
                Ok(kept) if kept.value.is_object() => {
                    let mut card = kept.plain(kept.value.clone());
                    if py::truthy(&card["error"]) {
                        return Err(card["error"].take());
                    }
                    card["_fetched_from"] = at.into();
                    return Ok((card, kept));
                }
                Ok(_) => format!("card not an object at {at}"),
                Err(_) => format!("non-JSON card at {at}"),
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
async fn fetch_models_card(app: &Arc<App>, url: &str, template: &Value) -> Option<Value> {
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
    Some(json!({
        "name": host.split(':').next(),
        "provider": {"organization": "Cardless"},
        "version": "0.3.0",
        "protocolVersion": "0.3.0",
        "skills": skills,
        "_cardless": true,
        "_fetched_from": at,
    }))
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
fn type_name(kept: &py::Kept, value: &Value) -> &'static str {
    // Only a number that stands for itself in `kept` is not what it reads as.
    if value.is_string() && !kept.exact(value, value) {
        let whole = kept.str(value).ends_with(|c: char| c.is_ascii_digit());
        return ["float", "int"][usize::from(whole)];
    }
    py::type_name(value)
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
        // The bytes may be more than Python's text: with a byte order mark this is no JSON.
        let read = py::loads(text).and_then(|_| py::Kept::numbers(&raw));
        let Ok(kept) = read else {
            continue;
        };
        let file = &kept.value;
        if py::truthy(file) && !file.is_object() {
            let kind = type_name(&kept, file);
            return Err(format!(
                "AttributeError: '{kind}' object has no attribute 'get'"
            ));
        }
        // The Python also walks a text or a table, and finds no peer in it.
        let listed = &file["peers"];
        let kind = type_name(&kept, listed);
        if py::truthy(listed) && ["bool", "int", "float"].contains(&kind) {
            return Err(format!("TypeError: '{kind}' object is not iterable"));
        }
        for peer in listed.as_array().into_iter().flatten() {
            let peer = kept.plain(peer.clone());
            let id = peer_id(&peer);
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
            by_id.insert(id, peer);
        }
    }
    Ok(by_id.into_iter().map(|(_, peer)| peer).collect())
}

fn peer_id(cfg: &Value) -> String {
    let id = py::str_or_empty(either(&cfg["id"], &cfg["peer_id"]));
    py::strip(&id).to_owned()
}

/// The part of a card that a peer's state shows, with the text `str` makes of the skill ids.
fn declared(card: &Value, str: impl Fn(&Value) -> String) -> Value {
    let interfaces = card["supportedInterfaces"].as_array().into_iter().flatten();
    let mut versions = std::iter::once(&card["protocolVersion"])
        .chain(interfaces.map(|interface| &interface["protocolVersion"]));
    let skills = card["skills"].as_array().into_iter().flatten();
    let skill = |skill: &Value| {
        json!({
            "id": str(&skill["id"]),
            "name": skill["name"],
            "description": skill["description"],
            "tags": either(&skill["tags"], &json!([])),
        })
    };
    let skills = skills.filter(|skill| py::truthy(&skill["id"])).map(skill);
    json!({
        "protocolVersion": versions.find(|version| py::truthy(version)),
        "agent_name": card["name"],
        "skills": skills.collect::<Value>(),
    })
}

/// This part of a card with null for each number that only a text can hold: where names are read, a number is none.
fn names_in(sent: &py::Kept, part: &Value) -> Value {
    match part {
        Value::Array(rows) => rows.iter().map(|row| names_in(sent, row)).collect(),
        Value::Object(rows) => {
            let rows = rows.iter();
            rows.map(|(key, row)| (key.clone(), names_in(sent, row)))
                .collect()
        }
        Value::String(_) if !sent.exact(part, part) && sent.has_str(part) => Value::Null,
        part => sent.plain(part.clone()),
    }
}

/// Whether the card is signed with the key on file for this peer. Recorded and logged only: it never keeps a peer out.
fn card_signature(app: &Arc<App>, id: &str, sent: Option<&py::Kept>) -> String {
    let Some(sent) = sent else {
        return "unsigned".into();
    };
    let key = passport_load_public(app, id);
    let (verdict, reason) = verify_sent_card(sent, key.as_ref());
    if verdict == Some(false) && reason != "no_public_key" {
        warning!("a2a client: agent card of peer {id} does not match its key: {reason}");
    }
    reason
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
    let publish = |state: Value, exact: Option<py::Kept>| {
        let mut table = peers.lock();
        if let Some(held) = table.peers.get_mut(&id) {
            *held = state;
            table.exact.remove(&id);
            table.exact.extend(exact.map(|kept| (id.clone(), kept)));
        }
    };
    peers.lock().peers.insert(id.clone(), state.clone());

    if !cfg.get("enabled").is_none_or(py::truthy) {
        state["status"] = "disabled".into();
        return publish(state, None);
    }
    if url.is_empty() {
        state["status"] = "config-error".into();
        state["error"] = "missing url".into();
        return publish(state, None);
    }
    if !headers.is_object() {
        state["status"] = "card-fetch-failed".into();
        state["error"] = "headers is not a table".into();
        return publish(state, None);
    }
    let (card, sent) = match fetch_card(app, url, &headers, PROBE_TIMEOUT_S).await {
        Ok((card, sent)) => (card, Some(sent)),
        Err(why) => match fetch_models_card(app, url, &headers).await {
            Some(card) => (card, None),
            None => {
                warning!(
                    "a2a client: card fetch and models probe failed for {id}: {}",
                    py::str(&why)
                );
                state["status"] = "card-fetch-failed".into();
                state["error"] = why;
                return publish(state, None);
            }
        },
    };
    let signed = card_signature(app, &id, sent.as_ref());
    // What a card says of its agent counts only when it is signed with the key on file.
    let attested = signed == "ok";
    let believed = sent.as_ref().filter(|_| attested);
    let believed = believed.map(|sent| names_in(sent, &sent.value));
    let identity = believed.as_ref().and_then(pn::peer_identity_profile);
    let profile = believed.as_ref().and_then(|names| {
        let mut profile = pn::peer_reasoning_profile(&card)?;
        let named = pn::peer_reasoning_profile(names)?;
        let fields = profile.as_object_mut()?;
        fields.shift_remove("capabilities");
        fields.extend(
            named
                .get("capabilities")
                .map(|all| ("capabilities".into(), all.clone())),
        );
        Some(profile)
    });
    let (mut shown, exact) = match sent {
        Some(mut sent) => {
            sent.value = declared(&sent.value, |id| sent.str(id));
            let shown = sent.plain(sent.value.clone());
            let differs = sent.value != shown;
            (shown, differs.then_some(sent))
        }
        None => (declared(&card, py::str), None),
    };
    let protocol = shown["protocolVersion"].clone();
    let skills = shown["skills"].take();
    let ids = skills.as_array().into_iter().flatten();
    let skill_ids: Vec<String> = ids.map(|skill| py::str(&skill["id"])).collect();
    let frames = app.part::<A2a>().payload_semantic_frame;
    state["status"] = "ready".into();
    state["card_signature"] = signed.into();
    state["card_attested"] = attested.into();
    state["protocolVersion"] = protocol.clone();
    state["agent_name"] = shown["agent_name"].take();
    state["payload_format"] = pn::negotiate(&card, frames).into();
    state["reasoning_profile"] = json!(profile);
    state["identity_profile"] = json!(identity);
    state["skills"] = skills.clone();
    state["card"] = card;
    publish(state, exact);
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
    if let Some(identity) = identity {
        agent["identity_profile"] = identity;
    }
    if settings.route_on_card_skills && !skill_ids.is_empty() {
        agent["card_skills"] = skills;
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
        let (card, _) = card.ok()?;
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

/// How this node's messages to a peer went so far, for the signed claims; None before the first one.
fn attestation(app: &App, peer_id: &str) -> Option<Value> {
    let (seen, evaluator) = (
        app.part::<PeerReputation>(),
        &app.part::<Settings>().a2a_self_id,
    );
    let rows = seen.rows();
    let counts = rows.iter().find(|row| row["peer_id"] == peer_id)?;
    let count = |key: &str| counts[key].as_i64().unwrap_or(0);
    let quality: f64 = format!("{:.6}", seen.score(peer_id)).parse().ok()?;
    (!evaluator.is_empty() && count("ok") + count("bad") > 0).then(|| {
        json!({
            "version": 1,
            "peer_id": peer_id,
            "evaluator": evaluator,
            "observed_successes": count("ok"),
            "observed_failures": count("bad"),
            "quality": quality,
            "source": "local_observed_delegation_outcomes",
        })
    })
}

/// Whether a peer's answer says that the work is done. An object without a state counts as done; a task in any other
/// state and an answer that is no object do not.
fn succeeded(reply: &Value) -> bool {
    let task = if reply["task"].is_object() {
        &reply["task"]
    } else {
        reply
    };
    let state = &task["status"]["state"];
    reply.is_object()
        && !py::truthy(&reply["error"])
        && (!py::truthy(state) || state == TS_COMPLETED)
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
    let seen = attestation(app, peer_id);
    let principal = a2a::a2a_principal_metadata(app, &signed, peer_id, context_id, seen.as_ref());
    if let Some(principal) = principal {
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
    let request = on_behalf(request);
    let failed = |error: String| Reply {
        value: json!({"error": error, "peer_id": peer_id}),
        kept: None,
        refused_shape: false,
    };
    let sent = async {
        let reply = request.send().await?;
        let kind = reply.header("content-type").unwrap_or_default().to_owned();
        Ok::<_, http::Error>((reply.status, kind, reply.bytes().await?))
    };
    let (status, kind, body) = match sent.await {
        Ok(reply) => reply,
        Err(why) => return failed(format!("http error: {why}")),
    };
    if status != 200 {
        let said = decoded(&kind, &body);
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
        match send_to_peer(app, peer_id, text, context_id, None).await {
            (value, Some(kept)) => kept.plain(value),
            (value, None) => value,
        }
    })
}

/// `a2a_send_message_to_peer`, with what puts the numbers back in the text of the value.
///
/// A peer that negotiated semantic frames gets one, with the effort asked for or else the one of its profile. If it refuses the shape after all, the same
/// request goes out once more as text, and the peer stays on text until its next probe.
pub(super) fn send_to_peer<'a>(
    app: &'a Arc<App>,
    peer_id: &'a str,
    text: &'a str,
    context_id: Option<&'a str>,
    effort: Option<&'a str>,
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
        let profile = &peer["reasoning_profile"];
        let effort = effort.or(profile["effort"].as_str());
        let frame = (peer["payload_format"] == pn::FORMAT_SEMANTIC_FRAME)
            .then(|| pn::request_frame(text, profile.get("maxOutputTokens"), effort));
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
            .record(peer_id, succeeded(&reply.value));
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
        body::{to_bytes, Body},
        extract::State,
        http::{HeaderMap, Method, Request, StatusCode, Uri},
        Router,
    };
    use std::os::unix::fs::PermissionsExt;
    use tower::ServiceExt;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    const CARD: &str = r#"{"name":"One","supportedInterfaces":[{"protocolVersion":"1.0"}],"capabilities":{"extensions":[{"uri":"urn:mios:a2a:ext:semantic-frame:v1","params":{"mediaType":"application/vnd.mios.semantic-frame+json","version":1}},{"uri":"REASONING","params":{"effort":"high","max_output_tokens":512}}]},"skills":[{"id":"plan","name":"Plan","tags":["t"]},{"name":"no id"},{"id":7}]}"#;
    const WIDE: &str = r#"{"name":-123456789012345678901234567890,"supportedInterfaces":[{"protocolVersion":1.5}],"skills":[{"name":"no id"},{"id":NaN,"name":"other"},{"id":98765432109876543210,"name":123456789012345678901,"description":18446744073709551615,"tags":[1,-9223372036854775809]}]}"#;
    const MODELS: &str =
        r#"{"data":[{"id":"Llama-3-8b"},{"id":"bge-large"},{"id":"flux-1"},{"x":1}]}"#;

    /// `/one` is an agent that declares frames but refuses them, `/bare` a model server without a card, `/wide` an
    /// agent named by numbers, everything else is no agent at all.
    async fn answer(
        State(seen): State<Seen>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: String,
    ) -> (StatusCode, [(&'static str, &'static str); 1], Vec<u8>) {
        let path = uri.path();
        let say = |status, kind, text: &[u8]| (status, [("content-type", kind)], text.to_vec());
        let ok = |text: &str| say(StatusCode::OK, "", text.as_bytes());
        if method == Method::GET {
            let key = headers.get("x-key").map(|key| key.to_str().unwrap());
            seen.lock().unwrap().push((path.into(), json!(key)));
            return match path {
                "/one/.well-known/agent.json" => {
                    ok(&CARD.replace("REASONING", pn::REASONING_PROFILE_EXTENSION_URI))
                }
                "/bare/v1/models" => ok(MODELS),
                "/bad/v1/agent-card" => ok("nope"),
                "/wide/.well-known/agent-card.json" => ok(WIDE),
                "/none/.well-known/agent.json" => say(StatusCode::INTERNAL_SERVER_ERROR, "", b"{}"),
                _ => say(StatusCode::NOT_FOUND, "", b"{}"),
            };
        }
        assert_eq!(headers["content-type"], "application/json");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!([&body["jsonrpc"], &body["method"]], ["2.0", "message/send"]);
        let part = &body["params"]["message"]["parts"][0];
        seen.lock()
            .unwrap()
            .push((path.into(), body["params"].clone()));
        let failed = StatusCode::INTERNAL_SERVER_ERROR;
        match (part["text"].as_str(), part["data"]["g"].as_str()) {
            (None, Some("kept")) => ok(r#"{"result": {"b": 2, "_fallback": true}}"#),
            (None, Some("mark")) => ok(r#"{"result": {"error": "own words", "_fallback": true}}"#),
            (None, _) => ok(r#"{"error": {"code": -32602, "message": "no frames"}}"#),
            (Some("boom"), _) => say(failed, "text/plain", "\u{e9}".repeat(300).as_bytes()),
            (Some("latin"), _) => say(failed, "text/plain; charset=ISO-8859-1", b"caf\xe9"),
            (Some("odd"), _) => ok("[1]"),
            (Some("junk"), _) => ok("x"),
            (Some("mark"), _) => ok("\u{feff}{\"result\":{\"b\":1,\"_fallback\":true}}"),
            (Some("loop"), _) => ok(
                r#"{"result":{"task":{"id":"task-loop-1","status":{"state":"completed"},"artifacts":[{"parts":[{"text":"artifact:loop"}]}]}}}"#,
            ),
            (Some("auth"), _) => ok(r#"{"error": {"code": -32001, "message": ""}}"#),
            _ => ok(r#"{"result": {"task": {"id": "t1"}}}"#),
        }
    }

    async fn network() -> (String, Seen) {
        let seen = Seen::default();
        let service = Router::new().fallback(answer).with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, service).await });
        (at, seen)
    }

    /// An App whose registry files hold these texts, lowest first.
    fn node(files: &[&str], env: &[(&str, &str)]) -> (Arc<App>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut registry_paths = vec![dir.path().join("missing.json")];
        for (at, text) in files.iter().enumerate() {
            registry_paths.push(dir.path().join(format!("{at}.json")));
            std::fs::write(&registry_paths[at + 1], text).unwrap();
        }
        // Without a signature the messages below stay comparable.
        let env = [&[("MIOS_PASSPORT_ENABLE", "false")], env].concat();
        let toml = "[a2a]\npayload_semantic_frame = true\n[ports]\nagent_pipe = 1\n";
        let app = App::for_test(toml, &env);
        let mut settings = Settings::build(&app);
        settings.a2a_council = true;
        settings.a2a_self_id = "bare".into();
        settings.route_on_card_skills = true;
        settings.a2a_peer_registry_paths = registry_paths;
        assert!(app.preset(settings));
        (app, dir)
    }

    /// A node that has probed the peers of three files: later entries replace earlier ones, and the NaN is no error.
    async fn started(at: &str, env: &[(&str, &str)]) -> (Arc<App>, tempfile::TempDir) {
        let low = r#"{"peers": [{"id": "one", "url": "http://old", "enabled": false}, {"id": "self", "url": "http://LOCALHOST:1/x"}, {"id": "off", "url": "AT", "enabled": false}]}"#;
        let high = r#"{"peers": [
            {"peer_id": "\u001c one ", "base_url": "AT/one/", "headers": {"X-Key": "k-${KEY}"}, "label": "L"},
            {"id": "bare", "url": "AT/bare"}, {"id": "bad", "url": "AT/bad"}, {"id": "none", "url": "AT/none/"},
            {"id": "nokey", "url": "AT/one", "headers": {"X-Key": "k ${UNSET}"}},
            {"id": "nohead", "url": "AT/one", "headers": ["X-Key"]},
            {"id": "nourl"}, {"id": "dead", "url": "http://127.0.0.1:2"}, {"id": "notext", "url": 5, "base_url": "AT"}, {"id": "wide", "url": "AT/wide"},
            {"url": "x"}, 3, NaN]}"#;
        let (low, high) = (low.replace("AT", at), high.replace("AT", at));
        let (app, dir) = node(&[&low, "not json", &high], env);
        a2a_client_startup(&app).await.unwrap();
        (app, dir)
    }

    /// A GET, or a POST when there is a body.
    async fn route(app: &Arc<App>, path: &str, body: &str) -> (u16, String) {
        let mut request = Request::new(Body::from(body.to_owned()));
        if !body.is_empty() {
            *request.method_mut() = Method::POST;
        }
        *request.uri_mut() = path.parse().unwrap();
        let service = a2a::router().with_state(app.clone());
        let reply = service.oneshot(request).await.unwrap();
        let status = reply.status().as_u16();
        let body = to_bytes(reply.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// The lines of a table, each a case and what it gives.
    fn rows(table: &str) -> impl Iterator<Item = (&str, &str)> + Clone {
        table
            .lines()
            .map(|line| line.trim().split_once(" => ").unwrap())
    }

    // The expected values are what the Python service produced against the same peers.
    #[tokio::test]
    async fn peers_are_found_probed_and_listed_as_in_python() {
        let (at, seen) = network().await;
        let (app, _dir) = started(&at, &[("KEY", "v")]).await;
        let held = app.part::<A2aPeers>();
        let peers = held.lock().peers.clone();
        let agents = app.part::<AgentRegistry>();
        let states = rows("one => ready true
            off => disabled false
            bare => ready true
            bad => card-fetch-failed false non-JSON card at AT/bad/v1/agent-card
            none => card-fetch-failed false 404 at AT/none/v1/agent-card
            nokey => card-fetch-failed false http error at AT/one/v1/agent-card: Illegal value for header X-Key
            nohead => card-fetch-failed false headers is not a table
            nourl => config-error false missing url
            dead => card-fetch-failed false http error at http://127.0.0.1:2/v1/agent-card: error sending request: client error (Connect): tcp connect error: Connection refused (os error 111)
            wide => ready true");
        assert_eq!(
            peers.keys().collect::<Vec<_>>(),
            states.clone().map(|(id, _)| id).collect::<Vec<_>>()
        );
        for (id, expected) in states {
            let agent = agents.get(&format!("a2a:{id}")).is_some();
            let (status, why) = (
                py::str(&peers[id]["status"]),
                py::str_or_empty(&peers[id]["error"]),
            );
            assert_eq!(
                format!("{status} {agent} {why}").trim_end(),
                expected.replace("AT", &at),
                "{id}"
            );
        }
        // The requests each got, in the order they came.
        let all = "agent-card.json agent.json agent-card models";
        for (peer, key, paths) in [
            ("bad", "null", all),
            ("bare", "null", all),
            ("none", "null", all),
            ("one", "k-v", "agent-card.json agent.json"),
            ("wide", "null", "agent-card.json"),
            ("off", "", ""),
        ] {
            let mut asked = seen.lock().unwrap().clone();
            asked.retain(|(path, held)| {
                path.starts_with(&format!("/{peer}/")) && held.as_str().unwrap_or("null") == key
            });
            let last = asked
                .iter()
                .map(|(path, _)| path.rsplit('/').next().unwrap());
            assert_eq!(last.collect::<Vec<_>>().join(" "), paths, "{peer}");
        }
        assert_eq!(seen.lock().unwrap().len(), 15);

        let from = |id: &str| py::str(&peers[id]["card"]["_fetched_from"]).replace(&at, "");
        assert_eq!(
            from("one") + " " + &from("bare"),
            "/one/.well-known/agent.json /bare/v1/models"
        );
        assert_eq!(peers["bare"]["card"]["_cardless"], true);
        for (id, expected) in rows(
            r#"one => {"id":"one","url":"AT/one","status":"ready","label":"L","card":null,"skills":[{"id":"plan","name":"Plan","description":null,"tags":["t"]},{"id":"7","name":null,"description":null,"tags":[]}],"headers_template":{"X-Key":"k-${KEY}"},"card_signature":"unsigned","card_attested":false,"protocolVersion":"1.0","agent_name":"One","payload_format":"semantic-frame","reasoning_profile":null,"identity_profile":null}
            bare => {"id":"bare","url":"AT/bare","status":"ready","label":"bare","card":null,"skills":[{"id":"text-generation","name":"Text Generation","description":"Generative text generation and reasoning capabilities","tags":[]},{"id":"embeddings","name":"Embeddings","description":"Vector embedding generation","tags":[]},{"id":"image-generation","name":"Image Generation","description":"Image generation and styling capabilities","tags":[]}],"headers_template":{},"card_signature":"unsigned","card_attested":false,"protocolVersion":"0.3.0","agent_name":"127.0.0.1","payload_format":"text","reasoning_profile":null,"identity_profile":null}
            a2a:one => {"endpoint":"","model":"one","role":"general","default":false,"lane":"remote","fanout":true,"a2a_peer_id":"one","research_only":false,"engines":{},"strengths":["plan","7"],"card_skills":[{"id":"plan","name":"Plan","description":null,"tags":["t"]},{"id":"7","name":null,"description":null,"tags":[]}]}"#,
        ) {
            let mut state = peers.get(id).cloned().or_else(|| agents.get(id)).unwrap();
            if let Some(card) = state.get_mut("card") {
                card.take();
            }
            assert_eq!(state.to_string(), expected.replace("AT", &at), "{id}");
        }
        let agent = agents.get("a2a:bare").unwrap();
        let kinds = ["text-generation", "embeddings", "image-generation"];
        assert_eq!(
            [&agent["fanout"], &agent["strengths"]],
            [&json!(false), &json!(kinds)]
        );
        let mut index = held.lock().skills.clone();
        index.sort();
        assert_eq!(
            json!(index).to_string(),
            r#"[["7",["one"]],["98765432109876543210",["wide"]],["embeddings",["bare"]],["image-generation",["bare"]],["nan",["wide"]],["plan",["one"]],["text-generation",["bare"]]]"#
        );

        // Numbers stay numbers for a caller, whatever their size; a new probe with another card replaces them.
        let name = r#""protocolVersion":1.5,"agent_name":-123456789012345678901234567890,"#;
        let skill = r#"{"id":"98765432109876543210","peers":[{"peer_id":"wide","name":123456789012345678901,"description":18446744073709551615,"tags":[1,-9223372036854775809]}]}"#;
        assert_eq!(
            peers["wide"]["agent_name"],
            "-123456789012345678901234567890"
        );
        for (path, text) in [("/v1/a2a/peers", name), ("/v1/a2a/skills", skill)] {
            assert!(route(&app, path, "").await.1.contains(text), "{path}");
        }
        held.lock().peers["wide"]["status"] = "connecting".into();
        let text = route(&app, "/v1/a2a/peers", "").await.1;
        assert!(!text.contains(name), "only while it is ready");
        for _ in 0..2 {
            probe_peer(&app, &json!({"id": "wide", "url": format!("{at}/one")})).await;
        }
        let text = route(&app, "/v1/a2a/peers", "").await.1;
        let name = r#""protocolVersion":"1.0","agent_name":"One","#;
        assert_eq!(
            (text.matches(name).count(), text.contains("1.5")),
            (2, false),
            "{text}"
        );
        let mut index = held.lock().skills.clone();
        index.retain(|(_, holders)| holders.contains(&"wide".to_owned()));
        assert_eq!(
            json!(index),
            json!([["plan", ["one", "wide"]], ["7", ["one", "wide"]]])
        );

        // The workers' tools are listed again after a probe, and only then.
        let core = || async {
            toolsurface::worker_tools_surface_async(&app, 0, "").await;
            toolsurface::worker_tools_core_cache(&app).unwrap()
        };
        let before = core().await;
        assert!(Arc::ptr_eq(&before, &core().await), "nothing new");
        probe_peer(&app, &json!({"id": "bad", "url": format!("{at}/bad")})).await;
        assert!(Arc::ptr_eq(&before, &core().await), "no new agent");
        probe_peer(&app, &json!({"id": "one", "url": format!("{at}/one")})).await;
        assert!(!Arc::ptr_eq(&before, &core().await), "a new agent");

        // A registry file, and the peers read from it or why it is refused; ^ is a byte order mark.
        let files = r#"[{}] => AttributeError: 'list' object has no attribute 'get'
            true => AttributeError: 'bool' object has no attribute 'get'
            NaN => AttributeError: 'float' object has no attribute 'get'
            {"peers": 5} => TypeError: 'int' object is not iterable
            {"peers": 100000000000000000000} => TypeError: 'int' object is not iterable
            {"peers": NaN} => TypeError: 'float' object is not iterable
            {"peers": -1e999} => TypeError: 'float' object is not iterable
            {"peers": true} => TypeError: 'bool' object is not iterable
            {"peers": "ab"} => []
            {"peers": "NaN"} => []
            [] => []
            {"peers": 0} => []
            nope => []
            ^{"peers": 5} => []
            {"peers": [{"id": 100000000000000000000}, {"id": 18446744073709551615}, NaN]} => ["100000000000000000000", "18446744073709551615"]"#;
        for (file, expected) in rows(files) {
            let (app, _dir) = node(&[&file.replace('^', "\u{feff}")], &[]);
            let outcome = a2a_client_startup(&app).await;
            let table = app.part::<A2aPeers>();
            let ids = format!("{:?}", table.lock().peers.keys().collect::<Vec<_>>());
            assert_eq!(outcome.map_or_else(|why| why, |()| ids), expected, "{file}");
        }

        seen.lock().unwrap().clear();
        let (switched_off, _dir) = started(&at, &[("MIOS_A2A_CLIENT_DISABLED", " Yes ")]).await;
        let without_port = App::for_test("", &[]);
        a2a_client_startup(&without_port).await.unwrap();
        for app in [switched_off, without_port] {
            assert!(app.part::<A2aPeers>().lock().peers.is_empty());
        }
        assert!(seen.lock().unwrap().is_empty());

        // [ports].agent_pipe and the environment, addresses that are ourselves, addresses that are not.
        let (new, old) = ("MIOS_PORTS_AGENT_PIPE", "MIOS_PORT_AGENT_PIPE");
        for (given, urls) in rows("8700 - - => 127.0.0.1:8700 LocalHost:8700/v1 [::1]:8700 0.0.0.0:8700 | 10.0.0.5:8700 127.0.0.1:9999
            8700 8650 - => 127.0.0.1:8650 | 127.0.0.1:8700
            9701 - - => 127.0.0.1:9701/v1 | 127.0.0.1:8700/v1
            9701 ${MIOS_PORTS_AGENT_PIPE} - => 127.0.0.1:9701/v1 | 127.0.0.1:${MIOS_PORTS_AGENT_PIPE}/v1 127.0.0.1
            9701 ${MIOS_PORTS_AGENT_PIPE} 9100 => 127.0.0.1:9100/v1 | 127.0.0.1:9701/v1
            9701 8650 9100 => 127.0.0.1:8650/v1 | 127.0.0.1:9100/v1") {
            let given: Vec<&str> = given.split(' ').collect();
            let mut env = vec![(new, given[1]), (old, given[2])];
            env.retain(|(_, value)| *value != "-");
            let app = App::for_test(&format!("[ports]\nagent_pipe = {}\n", given[0]), &env);
            let port = config::agent_pipe_port(&app).unwrap();
            let own = urls.split(" | ").next().unwrap().split(' ').count();
            for (at, url) in urls.replace("| ", "").split(' ').enumerate() {
                let is = self_peer_url(port, &format!("http://{url}"));
                assert_eq!(is, at < own, "{url} {given:?}");
            }
            assert!(!self_peer_url(port, ""), "{given:?}");
        }

        let toml = "[a2a]\ncouncil = true\nself_id = \" Node-A \"\nroute_on_card_skills = false\n";
        let env = [
            ("MIOS_A2A_COUNCIL", "off"),
            ("MIOS_A2A_SELF_ID", "B"),
            ("MIOS_A2A_ROUTE_ON_CARD_SKILLS", "on"),
        ];
        for (env, expected) in [
            (&[("HOME", "/h")][..], "true node-a false true"),
            (&env, "false b true false"),
        ] {
            let set = App::for_test(toml, env).part::<Settings>();
            let own_file = set.a2a_peer_registry_paths[2].starts_with("/h/.config");
            let (council, id, by_skill) =
                (set.a2a_council, &set.a2a_self_id, set.route_on_card_skills);
            assert_eq!(format!("{council} {id} {by_skill} {own_file}"), expected);
        }

        let bin = tempfile::tempdir().unwrap();
        let stub = bin.path().join("tailscale");
        let status = r#"{"Self": {"TailscaleIPs": ["9.9.9.9"]}, "Peer": {"a": {"Online": true, "TailscaleIPs": ["127.0.0.2", "fd::1"]}, "b": {"Online": false, "TailscaleIPs": ["127.0.0.3"]}, "c": {"Online": true}}}"#;
        let script =
            format!("#!/bin/sh\n[ \"$*\" = 'status --json' ] || exit 1\necho '{status}'\n");
        std::fs::write(&stub, script).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (one, bare) = (format!("{at}/one"), format!("{at}/bare"));
        let urls = format!("{one}/ , {bare},{one}");
        let mut env = vec![
            ("PATH", bin.path().to_str().unwrap()),
            ("MIOS_A2A_DISCOVER_URLS", &urls),
            ("MIOS_A2A_DISCOVER_PORT", "2"),
        ];
        let (app, _dir) = node(&[], &env);
        let candidates = tailnet_candidates(&app, 1).await;
        assert_eq!(candidates, [&one, &bare, "http://127.0.0.2:2"]);
        let known = HashSet::from([bare.clone()]);
        assert!(autodiscover_peers(&app, 1, &known).await.is_empty());
        env.push(("MIOS_A2A_TAILNET_DISCOVER", "true"));
        let (app, _dir) = node(&[], &env);
        let id = format!("auto-{}one", at["http://".len()..].replace(':', "-"));
        let found = json!({"id": id, "url": one, "label": "One", "_autodiscovered": true});
        assert_eq!(autodiscover_peers(&app, 1, &known).await, [found]);
    }

    #[tokio::test]
    async fn messages_and_replies_are_those_of_the_python() {
        let (at, seen) = network().await;
        let (app, _dir) = started(&at, &[]).await;
        let sent = || std::mem::take(&mut *seen.lock().unwrap());
        let send = |peer, text, context| a2a_send_message_to_peer(&app, peer, text, context);
        sent();
        for (text, context) in [("hi there", "ctx"), ("again", "")] {
            assert_eq!(send("one", text, Some(context)).await, json!({"id": "t1"}));
        }
        let mut requests = sent();
        for (path, params) in &mut requests {
            assert_eq!(path, "/one/a2a");
            let id = params["message"]["messageId"].take();
            assert_eq!(id.as_str().unwrap().len(), 32);
        }
        let requests: Vec<_> = requests
            .iter()
            .map(|(_, params)| params.to_string())
            .collect();
        assert_eq!(
            requests.join("\n"),
            r#"{"message":{"role":"ROLE_USER","messageId":null,"parts":[{"data":{"v":1,"k":"req","g":"hi there"},"mediaType":"application/vnd.mios.semantic-frame+json"}],"extensions":["urn:mios:a2a:ext:semantic-frame:v1"],"contextId":"ctx"},"configuration":{"acceptedOutputModes":["application/vnd.mios.semantic-frame+json","text/plain"]}}
{"message":{"role":"ROLE_USER","messageId":null,"parts":[{"text":"hi there","mediaType":"text/plain"}],"contextId":"ctx"}}
{"message":{"role":"ROLE_USER","messageId":null,"parts":[{"text":"again","mediaType":"text/plain"}]}}"#
        );
        let peers = app.part::<A2aPeers>();
        let one = peers.lock().peers["one"].clone();
        let format = [&one["payload_format"], &one["payload_fallback"]];
        assert_eq!(format, ["text", "no frames"]);

        // The last two for one: its own mark on a refused frame also asks for the text.
        let replies = r#"bare boom => {"error":"status 500: LONG","peer_id":"bare"}
bare latin => {"error":"status 500: café","peer_id":"bare"}
bare odd => {"error":"non-object response","peer_id":"bare"}
bare junk => {"error":"non-JSON response","peer_id":"bare"}
bare auth => {"error":"rpc error","code":-32001,"peer_id":"bare"}
bare loop => {"id":"task-loop-1","status":{"state":"completed"},"artifacts":[{"parts":[{"text":"artifact:loop"}]}]}
dead x => {"error":"peer dead not ready (card-fetch-failed)"}
bare mark => {"b":1}
one kept => {"b":2}
one mark => {"b":1}
off x => {"error":"peer off not ready (disabled)"}
zz x => {"error":"unknown A2A peer: zz"}"#
            .replace("LONG", &"\u{e9}".repeat(200));
        for (given, expected) in rows(&replies) {
            let (peer, text) = given.split_once(' ').unwrap();
            peers.lock().peers["one"]["payload_format"] = pn::FORMAT_SEMANTIC_FRAME.into();
            let expected: Value = serde_json::from_str(expected).unwrap();
            assert_eq!(send(peer, text, None).await, expected, "{given}");
        }
        let counts = app.part::<PeerReputation>().rows();
        let counts = counts
            .iter()
            .map(|r| json!([r["peer_id"], r["ok"], r["bad"]]));
        let counts: Value = counts.collect();
        assert_eq!(counts, json!([["bare", 1, 6], ["one", 4, 0]]));

        for (reply, good) in rows(
            r#"{} => true
{"error": "x", "status": {"state": "TASK_STATE_COMPLETED"}} => false
{"error": null, "status": {"state": ""}} => true
{"status": {"state": "TASK_STATE_COMPLETED"}} => true
{"status": {"state": "TASK_STATE_FAILED"}} => false
{"status": {"state": "TASK_STATE_WORKING"}} => false
{"status": {"state": "completed"}} => false
{"status": {"state": 1}} => false
{"status": "TASK_STATE_FAILED"} => true
{"task": {"status": {"state": "TASK_STATE_FAILED"}}} => false
{"task": 1, "status": {"state": "TASK_STATE_FAILED"}} => false
{} => true
"done" => false
[1] => false"#,
        ) {
            let reply: Value = serde_json::from_str(reply).unwrap();
            assert_eq!(succeeded(&reply).to_string(), good, "{reply}");
        }

        for (kind, body, text) in [
            ("", &b"\xc3\xa9\xe9"[..], "\u{e9}\u{fffd}"),
            ("; charset=nope", b"\xc3\xa9\xe9", "\u{e9}\u{fffd}"),
            ("; charset=latin-1", b"\xe9 \x80", "\u{e9} \u{80}"),
            (";Charset=\"ISO-8859-1\"; x=y", b"\xe9", "\u{e9}"),
            ("; charset=utf-16", b"\xff\xfe\xe9\0", "\u{e9}"),
            ("; charset=utf-16", b"\xff\xfe=\xd8\0\xde", "\u{1f600}"),
            ("; charset=utf-16", b"\xfe\xff\0\xe9", "\u{e9}"),
            ("; charset=UTF-16BE", b"\0\xe9", "\u{e9}"),
            ("; charset=utf-16-le", b"\xe9\0A", "\u{e9}\u{fffd}"),
        ] {
            let kind = format!("text/plain{kind}");
            assert_eq!(decoded(&kind, body), text, "{kind} {body:?}");
        }

        // The peer gets the text the Python makes of the value, or nothing.
        sent();
        for (order, text) in rows(
            r#""text":["\u00e9\ud83d\ude00",1] => ['é😀', 1]
"text":{"\ufffd":null},"x":["\ud800"] => {'\ufffd': None}
"text":["\ufffd"],"\ud800":1 => -
"text":["\ud800"] => -
"text":{"a":"x\udfff"} => -
"text":{"\ud800":1} => -
"text":"a\ud800" => -
"message":{"parts":[{"text":"a"},{"text":["\ud800"]}]} => -
"text":"a","contextId":"\ud800" => -"#,
        ) {
            let expected = match text {
                "-" => (400, r#"{"error":"half a surrogate pair is no text"}"#),
                _ => (200, r#"{"id":"t1"}"#),
            };
            let order = format!(r#"{{"peer_id":"bare",{order}}}"#);
            let (status, reply) = route(&app, "/v1/a2a/dispatch", &order).await;
            assert_eq!((status, reply.as_str()), expected, "{order}");
            let sent = sent().into_iter().next();
            let given = sent.map(|(_, params)| py::str(&params["message"]["parts"][0]["text"]));
            let given = given.unwrap_or("-".into()).replace('\u{fffd}', r"\ufffd");
            assert_eq!(given, text, "{order}");
        }

        // A message vouches for the text the receiver reads, in both forms.
        let keys = ("MIOS_PASSPORT_KEY_DIR", "/nonexistent");
        let (app, _dir) = started(&at, &[("MIOS_PASSPORT_ENABLE", "true"), keys]).await;
        sent();
        a2a_send_message_to_peer(&app, "one", " hi there ", Some("ctx")).await;
        let sent = sent();
        assert_eq!(sent.len(), 2);
        for (_, params) in sent {
            let claims = &params["message"]["metadata"]["mios_principal"]["claims"];
            // sha256 of "hi there"
            let hash = "9b96a1fe1d548cbbc960cc6a0286668fd74a763667b06366fb2324269fcabaa4";
            let got = [&claims["peer"], &claims["context"], &claims["text_sha256"]];
            assert_eq!(got, ["one", "ctx", hash]);
        }

        let frame = pn::frame_part(&pn::result_frame("done", true)).to_string();
        for (env, text) in rows(
            r#"{"artifacts": [{"parts": [{"text": " "}]}, {"parts": [{"text": " a"}, 3, {"text": "b "}]}]} => ab
{"artifacts": [{"parts": [FRAME]}]} => done
{"id":"task-loop-1","status":{"state":"completed"},"artifacts":[{"parts":[{"text":"artifact:loop"}]}]} => artifact:loop
{"status": {"message": {"parts": [{"text": "from-status"}]}}} => from-status
{"message": {"parts": [{"text": "m"}]}} => m
{"error": "x", "message": {"parts": [{"text": "m"}]}} => -
{} => -
null => -"#,
        ) {
            let read = serde_json::from_str(&env.replace("FRAME", &frame)).unwrap();
            assert_eq!(a2a_extract_text(&read), text.trim_matches('-'), "{env}");
        }
    }

    #[tokio::test]
    async fn a_signed_card_is_checked_with_the_key_on_file_and_blocks_nothing() {
        use crate::{
            federation::agentcard_sign::agent_card_signature, identity::principal::tests::keyed_app,
        };
        let (dir, _) = keyed_app();
        std::fs::rename(dir.path().join("agent-pipe"), dir.path().join("p1")).unwrap();
        let keys = ("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap());
        let app = App::for_test("", &[keys, ("MIOS_A2A_SELF_ID", "Agent-Pipe")]);
        let signer = App::for_test(
            "",
            &[
                ("MIOS_PASSPORT_KEY_DIR", dir.path().to_str().unwrap()),
                ("MIOS_PASSPORT_AGENT_NAME", "p1"),
            ],
        );
        let mut signed = json!({"name": "Peer", "skills": [],
            "capabilities": {"extensions": [{"uri": pn::REASONING_PROFILE_EXTENSION_URI, "params": {"effort": "high", "modelTier": "heavy"}}]},
            "x-mios": {"identity": {"trust_domain": "home", "max_permission": "read"}}});
        signed["signatures"] = json!([agent_card_signature(&signer, &signed).unwrap()]);
        let mut other = signed.clone();
        other["name"] = "Impostor".into();
        for (id, card, reason) in [
            ("p1", &signed, "ok"),
            ("p1", &other, "invalid_signature"),
            ("p2", &signed, "no_public_key"),
            ("p1", &json!({"name": "Peer"}), "unsigned"),
        ] {
            let card = card.to_string();
            let service = Router::new().fallback(move || std::future::ready(card.clone()));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, service).await });
            probe_peer(&app, &json!({"id": id, "url": url})).await;
            let text = route(&app, "/v1/a2a/peers", "").await.1;
            let listed: Value = serde_json::from_str(&text).unwrap();
            let peers = listed["peers"].as_array().unwrap();
            let peer = peers.iter().find(|peer| peer["id"] == id).unwrap();
            assert_eq!(
                [&peer["card_signature"], &peer["status"]],
                [reason, "ready"],
                "{id}"
            );
            // Nobody believes what an unproven card says of its agent.
            let state = app.part::<A2aPeers>().lock().peers[id].clone();
            let agent = app.part::<AgentRegistry>().get(&format!("a2a:{id}"));
            let held = [&state, &agent.unwrap()].map(|held| {
                let [effort, domain] = [
                    "/reasoning_profile/effort",
                    "/identity_profile/trust_domain",
                ]
                .map(|at| held.pointer(at).cloned());
                (effort, domain)
            });
            let (effort, domain) = (json!("high"), json!("home"));
            let believed = (reason == "ok").then_some((effort, domain)).unzip();
            assert_eq!(held, [believed.clone(), believed], "{id} {reason}");
            assert_eq!(state["card_attested"], reason == "ok", "{id} {reason}");
        }

        // A number is no name, also when only a text can hold it.
        let card = br#"{"x": [100000000000000000000, "100000000000000000000", 1e400, 5, "\ud800"], "y": -9223372036854775809}"#;
        let card = py::Kept::whole(card).unwrap();
        let want = json!({"x": [null, "100000000000000000000", null, 5, "\u{fffd}"], "y": null});
        assert_eq!(names_in(&card, &card.value), want);

        // What was seen of a peer goes into the signed claims once there is something, and only under the name that signs.
        let (at, seen) = network().await;
        let other = App::for_test("", &[keys]);
        for (app, want) in [
            (&app, r#"[null,[1,0,0.666667],[1,1,0.35]]"#),
            (&other, "[null,null,null]"),
        ] {
            probe_peer(app, &json!({"id": "bare", "url": format!("{at}/bare")})).await;
            for text in ["hi", "boom", "hi"] {
                a2a_send_message_to_peer(app, "bare", text, None).await;
            }
            let mut sent = std::mem::take(&mut *seen.lock().unwrap());
            sent.retain(|(path, _)| path.ends_with("/a2a"));
            let claimed = sent.iter().map(|(_, params)| {
                let claims = &params["message"]["metadata"]["mios_principal"]["claims"];
                let claim = claims.get("routing_attestation")?;
                let told = ["version", "peer_id", "evaluator", "source"].map(|key| &claim[key]);
                let source = "local_observed_delegation_outcomes";
                assert_eq!(
                    told,
                    [
                        &json!(1),
                        &json!("bare"),
                        &json!("agent-pipe"),
                        &json!(source)
                    ]
                );
                Some(["observed_successes", "observed_failures", "quality"].map(|key| &claim[key]))
            });
            let claimed: Vec<_> = claimed.collect();
            assert_eq!(json!(claimed).to_string(), want);
        }
    }
}
