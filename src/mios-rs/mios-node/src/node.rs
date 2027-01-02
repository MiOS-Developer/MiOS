// AI-hint: Micro-node networking daemon, peer discovery, and gossip protocol manager.
// AI-related: src/mios-rs/mios-node/src/main.rs, src/mios-rs/mios-node/src/wire.rs
//! MiOS Micro-Node Daemon & Network Peer Manager

use crate::capabilities::{
    extract_overlay_endpoints, is_tailscale_ip, probe_node_capabilities_with_transports,
    CapabilityRegistry, NodeAnnouncePayload,
};
use crate::executor::ExecutionEngine;
use crate::heartbeat::HeartbeatMonitor;
use crate::overlay::{HysteresisConfig, MultiTransportRouter, TransportType};
use crate::protocol::{
    Frame, HeartbeatPayload, MessageType, StateAckPayload, StateSyncPayload, TaskOffloadPayload,
    TaskResultPayload,
};
use crate::scheduler::{ScheduledTarget, TaskItem, TaskPriority, WorkStealingScheduler};
use crate::state_sync::StateStore;
use anyhow::{bail, Context, Result};
use chrono::Utc;
use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::time::{self, Duration};

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read_local_hostname(node_id: u32) -> String {
    if let Ok(content) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(env_host) = std::env::var("HOSTNAME") {
        let trimmed = env_host.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    format!("node-{node_id}")
}

fn require_positive_duration_secs(name: &str) -> Result<Duration> {
    let raw = crate::ssot::require(name)?;
    let secs = raw.parse::<u64>().with_context(|| {
        format!("{name} must be a positive integer number of seconds, got {raw:?}")
    })?;
    if secs == 0 {
        bail!("{name} must be greater than zero seconds");
    }
    Ok(Duration::from_secs(secs))
}

fn require_positive_usize(name: &str) -> Result<usize> {
    let raw = crate::ssot::require(name)?;
    let value = raw
        .parse::<usize>()
        .with_context(|| format!("{name} must be a positive integer, got {raw:?}"))?;
    if value == 0 {
        bail!("{name} must be greater than zero");
    }
    Ok(value)
}

fn require_positive_u32(name: &str) -> Result<u32> {
    let raw = crate::ssot::require(name)?;
    let value = raw
        .parse::<u32>()
        .with_context(|| format!("{name} must be a positive integer, got {raw:?}"))?;
    if value == 0 {
        bail!("{name} must be greater than zero");
    }
    Ok(value)
}

/// Runtime configuration for [`MiOSNode`], loaded from layered `mios.toml` / `MIOS_NODE_*` env
/// via [`NodeConfig::from_ssot`] in production or constructed directly in loopback tests.
#[derive(Debug, Clone)]
pub struct NodeConfig {
    pub bind_addr: SocketAddr,
    pub broadcast_addr: SocketAddr,
    pub heartbeat_interval: Duration,
    pub gossip_interval: Duration,
    pub degraded_threshold: Duration,
    pub eviction_threshold: Duration,
    pub state_path: String,
    pub compaction_interval: Duration,
    pub tombstone_ttl: Duration,
    pub announce_interval: Duration,
    pub announce_max_age: Duration,
    pub scheduler_workers: usize,
    pub max_queued_tasks: usize,
    pub route_fail_strikes: u32,
    pub route_recovery_dwell: Duration,
    pub route_recovery_strikes: u32,
    pub proc_stat_path: PathBuf,
    pub proc_meminfo_path: PathBuf,
    pub overlay_endpoints: HashMap<TransportType, SocketAddr>,
    pub probe_local_overlay: bool,
}

impl NodeConfig {
    pub fn from_ssot(port: u16) -> Result<Self> {
        Ok(Self {
            bind_addr: SocketAddr::from(([0, 0, 0, 0], port)),
            broadcast_addr: SocketAddr::from(([255, 255, 255, 255], port)),
            heartbeat_interval: require_positive_duration_secs("MIOS_NODE_HEARTBEAT_INTERVAL_S")?,
            gossip_interval: require_positive_duration_secs("MIOS_NODE_GOSSIP_INTERVAL_S")?,
            degraded_threshold: require_positive_duration_secs("MIOS_NODE_DEGRADED_THRESHOLD_S")?,
            eviction_threshold: require_positive_duration_secs("MIOS_NODE_EVICTION_THRESHOLD_S")?,
            state_path: crate::ssot::require("MIOS_NODE_STATE_PATH")?,
            compaction_interval: require_positive_duration_secs("MIOS_NODE_COMPACTION_INTERVAL_S")?,
            tombstone_ttl: require_positive_duration_secs("MIOS_NODE_TOMBSTONE_TTL_S")?,
            announce_interval: require_positive_duration_secs("MIOS_NODE_ANNOUNCE_INTERVAL_S")?,
            announce_max_age: require_positive_duration_secs("MIOS_NODE_ANNOUNCE_MAX_AGE_S")?,
            scheduler_workers: require_positive_usize("MIOS_NODE_SCHEDULER_WORKERS")?,
            max_queued_tasks: require_positive_usize("MIOS_NODE_MAX_QUEUED_TASKS")?,
            route_fail_strikes: require_positive_u32("MIOS_BLADE_COLLAPSE_FAIL_CHECKS")?,
            route_recovery_dwell: require_positive_duration_secs(
                "MIOS_BLADE_COLLAPSE_RECOVER_DWELL_S",
            )?,
            route_recovery_strikes: require_positive_u32("MIOS_NODE_ROUTE_RECOVERY_STRIKES")?,
            proc_stat_path: PathBuf::from("/proc/stat"),
            proc_meminfo_path: PathBuf::from("/proc/meminfo"),
            overlay_endpoints: HashMap::new(),
            probe_local_overlay: true,
        })
    }
}

/// Parses the aggregate `cpu ` line from `/proc/stat` into `(idle_all, total)` jiffies.
pub fn parse_proc_stat_cpu(content: &str) -> Option<(u64, u64)> {
    let line = content.lines().find(|l| l.starts_with("cpu "))?;
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let user: u64 = parts[1].parse().ok()?;
    let nice: u64 = parts[2].parse().ok()?;
    let system: u64 = parts[3].parse().ok()?;
    let idle: u64 = parts[4].parse().ok()?;
    let iowait: u64 = parts.get(5).and_then(|s| s.parse().ok()).unwrap_or(0);
    let irq: u64 = parts.get(6).and_then(|s| s.parse().ok()).unwrap_or(0);
    let softirq: u64 = parts.get(7).and_then(|s| s.parse().ok()).unwrap_or(0);
    let steal: u64 = parts.get(8).and_then(|s| s.parse().ok()).unwrap_or(0);

    let idle_all = idle.saturating_add(iowait);
    let non_idle = user
        .saturating_add(nice)
        .saturating_add(system)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    Some((idle_all, idle_all.saturating_add(non_idle)))
}

/// Computes integer CPU utilization percent (`0..=100`) from two `(idle_all, total)` samples.
pub fn cpu_pct_from_delta(prev: (u64, u64), curr: (u64, u64)) -> u8 {
    let totald = curr.1.saturating_sub(prev.1);
    if totald == 0 {
        return 0;
    }
    let idled = curr.0.saturating_sub(prev.0).min(totald);
    let busy = totald - idled;
    ((busy as f64 / totald as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

/// Parses `MemAvailable:` (in KiB) from `/proc/meminfo`, clamped to wire `u32`.
pub fn parse_proc_meminfo_available_kb(content: &str) -> Option<u32> {
    let line = content.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let val = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    Some(val.min(u32::MAX as u64) as u32)
}

/// Reads available memory in KiB from `path`; returns `0` if unavailable.
pub fn sample_mem_available_kb_from(path: &Path) -> u32 {
    fs::read_to_string(path)
        .ok()
        .and_then(|content| parse_proc_meminfo_available_kb(&content))
        .unwrap_or(0)
}

/// Reads available memory in KiB from `/proc/meminfo`; returns `0` if unavailable.
pub fn sample_mem_available_kb() -> u32 {
    sample_mem_available_kb_from(Path::new("/proc/meminfo"))
}

struct CpuSampler {
    path: PathBuf,
    prev: Option<(u64, u64)>,
}

impl CpuSampler {
    fn new(path: PathBuf) -> Self {
        let prev = fs::read_to_string(&path)
            .ok()
            .and_then(|content| parse_proc_stat_cpu(&content));
        Self { path, prev }
    }

    fn sample(&mut self) -> u8 {
        let curr = match fs::read_to_string(&self.path)
            .ok()
            .and_then(|content| parse_proc_stat_cpu(&content))
        {
            Some(sample) => sample,
            None => return 0,
        };
        let pct = match self.prev {
            Some(prev) => cpu_pct_from_delta(prev, curr),
            None => 0,
        };
        self.prev = Some(curr);
        pct
    }
}

/// Outcome emitted when sweeping a peer's LAN heartbeat liveness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteSweepEvent {
    FailedOver {
        peer_id: u32,
        transport: TransportType,
        endpoint: String,
    },
    PartitionedNoOverlay {
        peer_id: u32,
    },
}

/// Checks every registered peer's LAN heartbeat age, records missed heartbeats when overdue,
/// and reports failover strictly when the active route actually switches off `LanBroadcast`.
pub fn sweep_peer_routes(
    router: &MultiTransportRouter,
    hb_interval_ms: u64,
    now_ms: u64,
) -> Vec<RouteSweepEvent> {
    let mut events = Vec::new();
    for peer_id in router.registered_peers() {
        if let Some(last_success_ms) =
            router.transport_last_success_ms(peer_id, TransportType::LanBroadcast)
        {
            if now_ms.saturating_sub(last_success_ms) >= hb_interval_ms {
                let was_partitioned = router.is_peer_partitioned(peer_id);
                let prev_transport = router.select_route(peer_id).ok().map(|(t, _)| t);
                router.record_missed_heartbeat(peer_id, TransportType::LanBroadcast, now_ms);
                let now_partitioned = router.is_peer_partitioned(peer_id);
                let next_route = router.select_route(peer_id).ok();
                if prev_transport == Some(TransportType::LanBroadcast) {
                    if let Some((t, ep)) = next_route {
                        if t != TransportType::LanBroadcast {
                            events.push(RouteSweepEvent::FailedOver {
                                peer_id,
                                transport: t,
                                endpoint: ep,
                            });
                            continue;
                        }
                    }
                    if !was_partitioned && now_partitioned {
                        events.push(RouteSweepEvent::PartitionedNoOverlay { peer_id });
                    }
                }
            }
        }
    }
    events
}

/// Sends a framed message to `peer_id` using the active route in `router`.
pub async fn send_to_peer_via(
    router: &MultiTransportRouter,
    peer_id: u32,
    socket: &UdpSocket,
    frame: &Frame,
) -> Result<TransportType> {
    let (transport, endpoint) = router.select_route(peer_id)?;
    let target: SocketAddr = endpoint.parse().with_context(|| {
        format!("invalid endpoint {endpoint:?} for peer {peer_id} ({transport:?})")
    })?;
    let encoded = frame.encode()?;
    socket.send_to(&encoded, target).await?;
    Ok(transport)
}

/// Sends a framed message to every registered peer whose active route is an overlay transport.
async fn send_to_overlay_peers(router: &MultiTransportRouter, socket: &UdpSocket, frame: &Frame) {
    for peer_id in router.registered_peers() {
        if let Ok((transport, _)) = router.select_route(peer_id) {
            if transport != TransportType::LanBroadcast {
                let _ = send_to_peer_via(router, peer_id, socket, frame).await;
            }
        }
    }
}

/// Sends a reply through `router` when `peer_id` is a registered peer whose known endpoint
/// matches `fallback_addr`; otherwise replies straight to `fallback_addr` (preserving probes
/// with `node_id = 0` and ephemeral CLI/client sockets).
async fn send_reply_via(
    router: &MultiTransportRouter,
    peer_id: u32,
    fallback_addr: SocketAddr,
    socket: &UdpSocket,
    frame: &Frame,
) -> Result<()> {
    let fallback_str = fallback_addr.to_string();
    if peer_id != 0
        && router.has_peer(peer_id)
        && router
            .match_transport_for_endpoint(peer_id, &fallback_str)
            .is_some()
        && send_to_peer_via(router, peer_id, socket, frame)
            .await
            .is_ok()
    {
        return Ok(());
    }
    let encoded = frame.encode()?;
    socket.send_to(&encoded, fallback_addr).await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PeerInfo {
    pub node_id: u32,
    pub addr: SocketAddr,
    pub last_seen_secs: u64,
    pub uptime_secs: u64,
    pub cpu_load_pct: u8,
    pub mem_available_kb: u32,
    pub is_degraded: bool,
}

pub struct MiOSNode {
    pub node_id: u32,
    pub port: u16,
    pub config: NodeConfig,
    start_instant: Instant,
    pub active_tasks: Arc<AtomicU16>,
    pub state_store: Arc<Mutex<StateStore>>,
    pub execution_engine: Arc<ExecutionEngine>,
    pub scheduler: Arc<WorkStealingScheduler>,
    pending_replies: Arc<Mutex<HashMap<(u32, u64), SocketAddr>>>,
    task_notify: Arc<Notify>,
    pub heartbeat_monitor: Arc<Mutex<HeartbeatMonitor>>,
    pub capability_registry: Arc<CapabilityRegistry>,
    pub router: Arc<MultiTransportRouter>,
    pub routing_table: Arc<Mutex<HashMap<u32, PeerInfo>>>,
}

impl MiOSNode {
    pub fn new(node_id: u32, port: u16) -> Result<Self> {
        Self::with_config(node_id, NodeConfig::from_ssot(port)?)
    }

    pub fn with_config(node_id: u32, config: NodeConfig) -> Result<Self> {
        if config.scheduler_workers == 0 {
            bail!("scheduler_workers must be greater than zero");
        }
        if config.max_queued_tasks == 0 {
            bail!("max_queued_tasks must be greater than zero");
        }
        let state_store = Arc::new(Mutex::new(StateStore::with_persistence(
            node_id,
            &config.state_path,
        )?));
        let execution_engine = Arc::new(ExecutionEngine::new(state_store.clone()));
        let scheduler = Arc::new(WorkStealingScheduler::with_capacity(
            node_id,
            config.scheduler_workers,
            config.max_queued_tasks,
        ));
        let pending_replies = Arc::new(Mutex::new(HashMap::new()));
        let task_notify = Arc::new(Notify::new());
        let heartbeat_monitor = Arc::new(Mutex::new(HeartbeatMonitor::with_thresholds(
            node_id,
            config.heartbeat_interval.as_secs().max(1),
            config.degraded_threshold.as_secs().max(1),
            config.eviction_threshold.as_secs().max(1),
        )));
        let capability_registry = Arc::new(CapabilityRegistry::new());
        let router = Arc::new(MultiTransportRouter::new(Some(HysteresisConfig {
            fail_strikes_threshold: config.route_fail_strikes.max(1),
            recovery_dwell_ms: u64::try_from(config.route_recovery_dwell.as_millis())
                .unwrap_or(u64::MAX),
            recovery_strikes_threshold: config.route_recovery_strikes.max(1),
        })));
        let routing_table = Arc::new(Mutex::new(HashMap::new()));

        Ok(Self {
            node_id,
            port: config.bind_addr.port(),
            config,
            start_instant: Instant::now(),
            active_tasks: Arc::new(AtomicU16::new(0)),
            state_store,
            execution_engine,
            scheduler,
            pending_replies,
            task_notify,
            heartbeat_monitor,
            capability_registry,
            router,
            routing_table,
        })
    }

    /// Sends a framed message to `peer_id` over the transport currently selected by
    /// [`MultiTransportRouter`].
    pub async fn send_to_peer(
        &self,
        peer_id: u32,
        socket: &UdpSocket,
        frame: &Frame,
    ) -> Result<TransportType> {
        send_to_peer_via(&self.router, peer_id, socket, frame).await
    }

    pub async fn run(&self) -> Result<()> {
        let socket = Arc::new(UdpSocket::bind(self.config.bind_addr).await?);
        socket.set_broadcast(true)?;
        self.run_with_socket(socket).await
    }

    pub async fn run_with_socket(&self, socket: Arc<UdpSocket>) -> Result<()> {
        let local_addr = socket.local_addr()?;
        println!(
            "🚀 [MiOS Node {}] Online & Listening on UDP {}",
            self.node_id, local_addr
        );

        let start_instant = self.start_instant;

        struct TaskAbortGuard(Vec<tokio::task::JoinHandle<()>>);
        impl Drop for TaskAbortGuard {
            fn drop(&mut self) {
                for handle in self.0.drain(..) {
                    handle.abort();
                }
            }
        }
        let mut _bg_tasks = TaskAbortGuard(Vec::new());

        // 1. Spawn Heartbeat broadcast task (plus overlay unicast for partitioned peers)
        let node_id = self.node_id;
        let broadcast_hb = self.config.broadcast_addr;
        let heartbeat_interval = self.config.heartbeat_interval;
        let proc_stat_path = self.config.proc_stat_path.clone();
        let proc_meminfo_path = self.config.proc_meminfo_path.clone();
        let active_tasks_hb = self.active_tasks.clone();
        let router_hb = self.router.clone();
        let socket_hb = socket.clone();
        _bg_tasks.0.push(tokio::spawn(async move {
            let mut interval = time::interval(heartbeat_interval);
            let mut cpu_sampler = CpuSampler::new(proc_stat_path);
            loop {
                interval.tick().await;
                let payload = HeartbeatPayload {
                    uptime_secs: start_instant.elapsed().as_secs(),
                    cpu_load_pct: cpu_sampler.sample(),
                    mem_available_kb: sample_mem_available_kb_from(&proc_meminfo_path),
                    active_tasks: active_tasks_hb.load(Ordering::Relaxed),
                };
                if let Ok(payload_bytes) = serde_json::to_vec(&payload) {
                    let frame = Frame::new(MessageType::Heartbeat, node_id, payload_bytes);
                    if let Ok(encoded) = frame.encode() {
                        let _ = socket_hb.send_to(&encoded, broadcast_hb).await;
                    }
                    send_to_overlay_peers(&router_hb, &socket_hb, &frame).await;
                }
            }
        }));

        // 2. Spawn Peer Health, Capability & Route Failover Sweep task
        let monitor_sweep = self.heartbeat_monitor.clone();
        let routing_sweep = self.routing_table.clone();
        let cap_reg_sweep = self.capability_registry.clone();
        let router_sweep = self.router.clone();
        let announce_max_age_secs = self.config.announce_max_age.as_secs().max(1);
        let hb_interval_ms = u64::try_from(heartbeat_interval.as_millis()).unwrap_or(u64::MAX);
        _bg_tasks.0.push(tokio::spawn(async move {
            let mut interval = time::interval(heartbeat_interval);
            loop {
                interval.tick().await;
                let now_secs = start_instant.elapsed().as_secs();
                let now_ms = u64::try_from(start_instant.elapsed().as_millis()).unwrap_or(u64::MAX);
                let sweep = {
                    let mut monitor = monitor_sweep.lock().unwrap_or_else(|e| e.into_inner());
                    monitor.sweep(now_secs)
                };
                for event in sweep_peer_routes(&router_sweep, hb_interval_ms, now_ms) {
                    match event {
                        RouteSweepEvent::FailedOver {
                            peer_id,
                            transport,
                            endpoint,
                        } => {
                            println!(
                                "🔀 [MiOS Node {}] Peer {} LAN partitioned; failed over to overlay ({:?} -> {})",
                                node_id, peer_id, transport, endpoint
                            );
                        }
                        RouteSweepEvent::PartitionedNoOverlay { peer_id } => {
                            println!(
                                "⚠️ [MiOS Node {}] Peer {} LAN partitioned; no overlay route registered",
                                node_id, peer_id
                            );
                        }
                    }
                }
                let evicted_caps =
                    cap_reg_sweep.evict_stale(announce_max_age_secs, current_unix_secs());
                if evicted_caps > 0 {
                    println!(
                        "🧹 [MiOS Node {}] Evicted {} stale capability announce(s)",
                        node_id, evicted_caps
                    );
                }
                if !sweep.healthy_peers.is_empty()
                    || !sweep.degraded_peers.is_empty()
                    || !sweep.evicted_peers.is_empty()
                {
                    let mut table = routing_sweep.lock().unwrap_or_else(|e| e.into_inner());
                    for id in &sweep.healthy_peers {
                        if let Some(peer) = table.get_mut(id) {
                            peer.is_degraded = false;
                        }
                    }
                    for id in &sweep.degraded_peers {
                        if let Some(peer) = table.get_mut(id) {
                            peer.is_degraded = true;
                        }
                        println!("⚠️ [MiOS Node {}] Peer {} marked DEGRADED", node_id, id);
                    }
                    for notice in &sweep.evicted_peers {
                        table.remove(&notice.node_id);
                        println!(
                            "🗑️ [MiOS Node {}] Peer {} EVICTED ({})",
                            node_id, notice.node_id, notice.reason
                        );
                    }
                }
            }
        }));

        // 2b. Spawn Periodic Capability Announce broadcast task (plus overlay unicast)
        let announce_interval = self.config.announce_interval;
        let broadcast_announce = self.config.broadcast_addr;
        let router_announce = self.router.clone();
        let probe_local_overlay = self.config.probe_local_overlay;
        let overlay_endpoints = self.config.overlay_endpoints.clone();
        let announce_port = local_addr.port();
        let socket_announce = socket.clone();
        _bg_tasks.0.push(tokio::spawn(async move {
            let mut interval = time::interval(announce_interval);
            let hostname = read_local_hostname(node_id);
            loop {
                interval.tick().await;
                let extra_overlay = overlay_endpoints.clone();
                let caps = tokio::task::spawn_blocking(move || {
                    probe_node_capabilities_with_transports(
                        announce_port,
                        probe_local_overlay,
                        &extra_overlay,
                    )
                })
                .await
                .ok();
                if let Some(caps) = caps {
                    let payload = NodeAnnouncePayload::new(node_id, hostname.clone(), caps);
                    if let Ok(frame) = payload.to_frame() {
                        if let Ok(encoded) = frame.encode() {
                            let _ = socket_announce.send_to(&encoded, broadcast_announce).await;
                        }
                        send_to_overlay_peers(&router_announce, &socket_announce, &frame).await;
                    }
                }
            }
        }));

        // 3. Spawn Anti-Entropy State Gossip task (plus overlay unicast for partitioned peers)
        let state_store_gossip = self.state_store.clone();
        let socket_gossip = socket.clone();
        let broadcast_gossip = self.config.broadcast_addr;
        let router_gossip = self.router.clone();
        let gossip_interval = self.config.gossip_interval;
        _bg_tasks.0.push(tokio::spawn(async move {
            let mut interval = time::interval(gossip_interval);
            loop {
                interval.tick().await;
                let (vc, elems) = {
                    let store = state_store_gossip.lock().unwrap_or_else(|e| e.into_inner());
                    (store.vector_clock.clone(), store.replicable_elements())
                };

                if !elems.is_empty() {
                    let sync_payload = StateSyncPayload {
                        vector_clock: vc,
                        mutations: elems,
                    };
                    if let Ok(payload_bytes) = serde_json::to_vec(&sync_payload) {
                        let frame = Frame::new(MessageType::StateSync, node_id, payload_bytes);
                        if let Ok(encoded) = frame.encode() {
                            let _ = socket_gossip.send_to(&encoded, broadcast_gossip).await;
                        }
                        send_to_overlay_peers(&router_gossip, &socket_gossip, &frame).await;
                    }
                }
            }
        }));

        // 4. Spawn Periodic State Compaction & Snapshot task
        let state_store_compact = self.state_store.clone();
        let compaction_interval = self.config.compaction_interval;
        let tombstone_ttl_ns =
            u64::try_from(self.config.tombstone_ttl.as_nanos()).unwrap_or(u64::MAX);
        _bg_tasks.0.push(tokio::spawn(async move {
            let mut interval = time::interval(compaction_interval);
            // Skip immediate t=0 tick so compaction runs after a full interval elapses.
            interval.tick().await;
            loop {
                interval.tick().await;
                let now_ns = Utc::now().timestamp_nanos_opt().unwrap_or(0).max(0) as u64;
                let res = {
                    let mut store = state_store_compact
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    store.compact_disk_storage(now_ns, tombstone_ttl_ns)
                };
                match res {
                    Ok(stats) => {
                        println!(
                            "🧹 [MiOS Node {}] State compaction done (purged={}, retained={}, active={}, reclaimed={}B)",
                            node_id,
                            stats.tombstones_purged,
                            stats.tombstones_retained,
                            stats.active_elements,
                            stats.disk_bytes_reclaimed
                        );
                    }
                    Err(err) => {
                        eprintln!("❌ [MiOS Node {}] State compaction failed: {}", node_id, err);
                    }
                }
            }
        }));

        // 5. Spawn WorkStealingScheduler worker tasks (Wasm executes on blocking pool)
        for worker_id in 0..self.scheduler.num_workers {
            let scheduler_w = self.scheduler.clone();
            let engine_w = self.execution_engine.clone();
            let replies_w = self.pending_replies.clone();
            let router_w = self.router.clone();
            let notify_w = self.task_notify.clone();
            let active_w = self.active_tasks.clone();
            let socket_w = socket.clone();
            _bg_tasks.0.push(tokio::spawn(async move {
                loop {
                    let notified = notify_w.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();

                    if let Some(item) = scheduler_w.pop_task(worker_id) {
                        let origin_node_id = item.origin_node_id;
                        let reply_key = origin_node_id.map(|src| (src, item.task_id));
                        let reply_addr = reply_key.and_then(|key| {
                            replies_w
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .remove(&key)
                        });
                        let priority_u8 = (item.priority != TaskPriority::Normal)
                            .then_some(item.priority.as_u8());
                        let payload = TaskOffloadPayload {
                            task_id: item.task_id,
                            tier: item.tier,
                            target_arch: item.target_arch,
                            memory_limit_bytes: item.memory_limit_bytes,
                            execution_timeout_ms: item.execution_timeout_ms,
                            code_bytes: item.code_bytes,
                            input_data: item.input_data,
                            signature: item.signature,
                            public_key: item.public_key,
                            priority: priority_u8,
                        };
                        let engine_run = engine_w.clone();
                        let exec_result =
                            tokio::task::spawn_blocking(move || engine_run.execute_task(&payload))
                                .await;
                        let _ = active_w.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                            Some(v.saturating_sub(1))
                        });
                        if let (Ok(result), Some(src_node), Some(addr)) =
                            (exec_result, origin_node_id, reply_addr)
                        {
                            if let Ok(result_bytes) = serde_json::to_vec(&result) {
                                let resp_frame =
                                    Frame::new(MessageType::TaskResult, node_id, result_bytes);
                                let _ = send_reply_via(
                                    &router_w,
                                    src_node,
                                    addr,
                                    &socket_w,
                                    &resp_frame,
                                )
                                .await;
                            }
                        }
                        continue;
                    }

                    notified.await;
                }
            }));
        }

        // Main UDP Receive Loop
        let mut buf = vec![0u8; 65535];
        loop {
            let (len, src_addr) = socket.recv_from(&mut buf).await?;
            if let Ok(frame) = Frame::decode(&buf[..len]) {
                if frame.header.node_id == self.node_id {
                    continue;
                }
                self.handle_frame(frame, src_addr, &socket).await?;
            }
        }
    }

    async fn handle_frame(
        &self,
        frame: Frame,
        src_addr: SocketAddr,
        socket: &UdpSocket,
    ) -> Result<()> {
        match frame.header.msg_type {
            MessageType::Heartbeat => {
                if let Ok(payload) = serde_json::from_slice::<HeartbeatPayload>(&frame.payload) {
                    let now_secs = self.start_instant.elapsed().as_secs();
                    let now_ms =
                        u64::try_from(self.start_instant.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let src_str = src_addr.to_string();
                    let transport = self
                        .router
                        .match_transport_for_endpoint(frame.header.node_id, &src_str)
                        .unwrap_or_else(|| {
                            if is_tailscale_ip(src_addr.ip()) {
                                TransportType::Tailscale
                            } else {
                                TransportType::LanBroadcast
                            }
                        });
                    let mut endpoints = HashMap::new();
                    endpoints.insert(transport, src_str);
                    self.router
                        .upsert_peer_endpoints(frame.header.node_id, endpoints);
                    self.router
                        .record_heartbeat(frame.header.node_id, transport, 0, now_ms);
                    {
                        let mut monitor = self
                            .heartbeat_monitor
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        monitor.record_heartbeat(
                            frame.header.node_id,
                            src_addr,
                            payload.uptime_secs,
                            payload.cpu_load_pct,
                            payload.mem_available_kb,
                            now_secs,
                        );
                    }
                    let mut table = self.routing_table.lock().unwrap_or_else(|e| e.into_inner());
                    table.insert(
                        frame.header.node_id,
                        PeerInfo {
                            node_id: frame.header.node_id,
                            addr: src_addr,
                            last_seen_secs: now_secs,
                            uptime_secs: payload.uptime_secs,
                            cpu_load_pct: payload.cpu_load_pct,
                            mem_available_kb: payload.mem_available_kb,
                            is_degraded: false,
                        },
                    );
                    println!(
                        "❤️ [MiOS Node {}] Heartbeat from Peer {} ({})",
                        self.node_id, frame.header.node_id, src_addr
                    );
                }
            }
            MessageType::NodeAnnounce => {
                if let Ok(payload) = NodeAnnouncePayload::from_frame(&frame) {
                    if payload.node_id != frame.header.node_id {
                        return Ok(());
                    }
                    let peer_id = payload.node_id;
                    let hostname = payload.hostname.clone();
                    let mut endpoints = extract_overlay_endpoints(&payload.capabilities.transports);
                    let src_str = src_addr.to_string();
                    let src_is_overlay = endpoints.values().any(|ep| ep == &src_str);
                    if !self.router.has_peer(peer_id) && !src_is_overlay {
                        let src_transport = if is_tailscale_ip(src_addr.ip()) {
                            TransportType::Tailscale
                        } else {
                            TransportType::LanBroadcast
                        };
                        endpoints.insert(src_transport, src_str);
                    }
                    let prev_transport = self.router.select_route(peer_id).ok().map(|(t, _)| t);
                    if !endpoints.is_empty() {
                        self.router.upsert_peer_endpoints(peer_id, endpoints);
                        if prev_transport == Some(TransportType::LanBroadcast) {
                            if let Ok((next_t, next_ep)) = self.router.select_route(peer_id) {
                                if next_t != TransportType::LanBroadcast {
                                    println!(
                                        "🔀 [MiOS Node {}] Peer {} LAN partitioned; failed over to overlay ({:?} -> {})",
                                        self.node_id, peer_id, next_t, next_ep
                                    );
                                }
                            }
                        }
                    }
                    let now_utc = current_unix_secs();
                    self.capability_registry.register_announce(payload, now_utc);
                    println!(
                        "📡 [MiOS Node {}] NodeAnnounce from Peer {} ({})",
                        self.node_id, peer_id, hostname
                    );
                }
            }
            MessageType::StateSync => {
                if let Ok(payload) = serde_json::from_slice::<StateSyncPayload>(&frame.payload) {
                    let applied_count = {
                        let mut store = self.state_store.lock().unwrap_or_else(|e| e.into_inner());
                        store.merge_remote_store(payload.vector_clock, payload.mutations)
                    };

                    println!(
                        "🔄 [MiOS Node {}] StateSync from Peer {}: Merged {} state elements",
                        self.node_id, frame.header.node_id, applied_count
                    );

                    let ack = StateAckPayload {
                        node_id: self.node_id,
                        applied_count,
                    };
                    if let Ok(ack_bytes) = serde_json::to_vec(&ack) {
                        let ack_frame = Frame::new(MessageType::StateAck, self.node_id, ack_bytes);
                        let _ = send_reply_via(
                            &self.router,
                            frame.header.node_id,
                            src_addr,
                            socket,
                            &ack_frame,
                        )
                        .await;
                    }
                }
            }
            MessageType::StateAck => {
                if let Ok(payload) = serde_json::from_slice::<StateAckPayload>(&frame.payload) {
                    println!(
                        "👍 [MiOS Node {}] StateAck from Peer {}: {} elements synced",
                        self.node_id, payload.node_id, payload.applied_count
                    );
                }
            }
            MessageType::TaskOffload => {
                if let Ok(payload) = serde_json::from_slice::<TaskOffloadPayload>(&frame.payload) {
                    let priority = payload
                        .priority
                        .and_then(TaskPriority::from_u8)
                        .unwrap_or(TaskPriority::Normal);
                    println!(
                        "⚡ [MiOS Node {}] Queued Task Offload Request ID {} from Node {} (priority={:?})",
                        self.node_id, payload.task_id, frame.header.node_id, priority
                    );

                    let mut item = TaskItem::new(
                        payload.task_id,
                        priority,
                        payload.tier,
                        payload.code_bytes,
                        payload.input_data,
                    );
                    item.target_arch = payload.target_arch;
                    item.memory_limit_bytes = payload.memory_limit_bytes;
                    item.execution_timeout_ms = payload.execution_timeout_ms;
                    item.signature = payload.signature;
                    item.public_key = payload.public_key;
                    item.origin_node_id = Some(frame.header.node_id);
                    item.submitted_at_ms =
                        u64::try_from(self.start_instant.elapsed().as_millis()).unwrap_or(u64::MAX);

                    let reply_key = (frame.header.node_id, item.task_id);
                    let prev_reply = {
                        let mut replies = self
                            .pending_replies
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        replies.insert(reply_key, src_addr)
                    };
                    match self.scheduler.submit_task(item, None) {
                        ScheduledTarget::Rejected(reason) => {
                            {
                                let mut replies = self
                                    .pending_replies
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                if let Some(prev) = prev_reply {
                                    replies.insert(reply_key, prev);
                                } else {
                                    replies.remove(&reply_key);
                                }
                            }
                            eprintln!(
                                "⚠️ [MiOS Node {}] Rejected Task Offload Request ID {} from Node {}: {}",
                                self.node_id, payload.task_id, frame.header.node_id, reason
                            );
                            let rejected = TaskResultPayload {
                                task_id: payload.task_id,
                                success: false,
                                exit_code: -1,
                                output_data: Vec::new(),
                                error_msg: Some(reason),
                            };
                            if let Ok(result_bytes) = serde_json::to_vec(&rejected) {
                                let resp_frame =
                                    Frame::new(MessageType::TaskResult, self.node_id, result_bytes);
                                let _ = send_reply_via(
                                    &self.router,
                                    frame.header.node_id,
                                    src_addr,
                                    socket,
                                    &resp_frame,
                                )
                                .await;
                            }
                        }
                        ScheduledTarget::Local | ScheduledTarget::Offload(_) => {
                            self.active_tasks.fetch_add(1, Ordering::Relaxed);
                            self.task_notify.notify_waiters();
                        }
                    }
                }
            }
            MessageType::TaskResult => {
                if let Ok(payload) = serde_json::from_slice::<TaskResultPayload>(&frame.payload) {
                    println!(
                        "✅ [MiOS Node {}] Received Task Result ID {} (Success: {})",
                        self.node_id, payload.task_id, payload.success
                    );
                    if let Ok(output_str) = String::from_utf8(payload.output_data) {
                        println!("   Result Output: {}", output_str);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn each_kind_of_frame_gets_its_own_answer() {
        // Its own settings: `new` reads the machine's.
        let dir = tempfile::tempdir().unwrap();
        let config = NodeConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            broadcast_addr: "127.0.0.1:0".parse().unwrap(),
            heartbeat_interval: Duration::from_secs(60),
            gossip_interval: Duration::from_secs(60),
            degraded_threshold: Duration::from_secs(10),
            eviction_threshold: Duration::from_secs(15),
            state_path: dir.path().join("state.json").display().to_string(),
            compaction_interval: Duration::from_secs(3600),
            tombstone_ttl: Duration::from_secs(86400),
            announce_interval: Duration::from_secs(60),
            announce_max_age: Duration::from_secs(90),
            scheduler_workers: 2,
            max_queued_tasks: 64,
            route_fail_strikes: 3,
            route_recovery_dwell: Duration::from_secs(120),
            route_recovery_strikes: 3,
            proc_stat_path: "/proc/stat".into(),
            proc_meminfo_path: "/proc/meminfo".into(),
            overlay_endpoints: HashMap::new(),
            probe_local_overlay: false,
        };
        let node = MiOSNode::with_config(10, config).unwrap();
        let mut peer = StateStore::new(20);
        peer.set("mesh.domain".to_string(), b"mios.local".to_vec());
        let heartbeat = HeartbeatPayload {
            uptime_secs: 60,
            cpu_load_pct: 5,
            mem_available_kb: 1024,
            active_tasks: 0,
        };
        let sync = StateSyncPayload {
            vector_clock: peer.vector_clock.clone(),
            mutations: peer.replicable_elements(),
        };
        let task = TaskOffloadPayload {
            task_id: 7,
            priority: None,
            tier: 1,
            target_arch: 0,
            memory_limit_bytes: 1024 * 1024,
            execution_timeout_ms: 1000,
            code_bytes: crate::sandbox::wasm::ECHO_MODULE.to_vec(),
            input_data: b"ping".to_vec(),
            signature: None,
            public_key: None,
        };

        // The node runs whole: its workers answer a task, not the loop that takes the frame.
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let to = socket.local_addr().unwrap();
        let node = Arc::new(node);
        let running = node.clone();
        let running = tokio::spawn(async move { running.run_with_socket(socket).await });
        let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let from = sender.local_addr().unwrap();
        // Silent kinds come first, so an answer to one of them would arrive in the place of the next.
        for (kind, payload, answer) in [
            (MessageType::Heartbeat, serde_json::to_vec(&heartbeat), None),
            (MessageType::NodeAnnounce, Ok(b"{}".to_vec()), None),
            (MessageType::StateSync, Ok(b"not json".to_vec()), None),
            (
                MessageType::StateSync,
                serde_json::to_vec(&sync),
                Some(MessageType::StateAck),
            ),
            (
                MessageType::TaskOffload,
                serde_json::to_vec(&task),
                Some(MessageType::TaskResult),
            ),
        ] {
            let frame = Frame::new(kind, 20, payload.unwrap());
            sender.send_to(&frame.encode().unwrap(), to).await.unwrap();
            let Some(answer) = answer else { continue };
            let mut buf = vec![0; 65535];
            let wait = time::timeout(Duration::from_secs(30), sender.recv(&mut buf));
            let len = wait.await.expect("an answer").unwrap();
            let got = Frame::decode(&buf[..len]).unwrap();
            assert_eq!((got.header.msg_type, got.header.node_id), (answer, 10));
            if answer == MessageType::StateAck {
                let ack: StateAckPayload = serde_json::from_slice(&got.payload).unwrap();
                assert_eq!((ack.node_id, ack.applied_count), (10, 1));
            } else {
                let result: TaskResultPayload = serde_json::from_slice(&got.payload).unwrap();
                assert_eq!((result.task_id, result.success), (7, true));
                assert_eq!(result.output_data, b"ping");
            }
        }
        running.abort();
        let table = node.routing_table.lock().unwrap();
        assert_eq!((table.len(), table[&20].addr), (1, from));
        let store = node.state_store.lock().unwrap();
        assert_eq!(store.get("mesh.domain"), Some(&b"mios.local".to_vec()));
    }

    #[test]
    fn parses_proc_stat_cpu_and_computes_delta_pct() {
        let sample_1 = "cpu  100 0 50 800 50 0 0 0 0 0\ncpu0 50 0 25 400 25 0 0 0 0 0\n";
        let sample_2 = "cpu  150 0 75 825 50 0 0 0 0 0\n";

        let s1 = parse_proc_stat_cpu(sample_1).unwrap();
        let s2 = parse_proc_stat_cpu(sample_2).unwrap();
        assert_eq!(s1, (850, 1000));
        assert_eq!(s2, (875, 1100));
        // delta total = 100, delta idle = 25, busy = 75 -> 75%
        assert_eq!(cpu_pct_from_delta(s1, s2), 75);
        // Zero delta returns 0 (no divide-by-zero).
        assert_eq!(cpu_pct_from_delta(s1, s1), 0);
        // Counter reset / malformed lines return safely.
        assert_eq!(cpu_pct_from_delta(s2, s1), 0);
        assert_eq!(parse_proc_stat_cpu("intr 123\n"), None);
        assert_eq!(parse_proc_stat_cpu("cpu  10 20\n"), None);
    }

    #[test]
    fn parses_proc_meminfo_available_kb_and_clamps_u32() {
        let meminfo = "MemTotal:       16384000 kB\nMemFree:         2048000 kB\nMemAvailable:   12345678 kB\n";
        assert_eq!(parse_proc_meminfo_available_kb(meminfo), Some(12_345_678));

        let huge = format!("MemAvailable: {} kB\n", (u32::MAX as u64) + 999);
        assert_eq!(parse_proc_meminfo_available_kb(&huge), Some(u32::MAX));

        assert_eq!(parse_proc_meminfo_available_kb("MemTotal: 1000 kB\n"), None);
        assert_eq!(
            parse_proc_meminfo_available_kb("MemAvailable: nope kB\n"),
            None
        );
    }
}
