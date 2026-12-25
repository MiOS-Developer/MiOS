// AI-hint: Loopback integration tests verifying live wiring of MiOSNode daemon behaviors.
// AI-related: src/mios-rs/mios-node/src/node.rs, src/mios-rs/mios-node/src/heartbeat.rs, src/mios-rs/mios-node/src/state_sync.rs

use chrono::Utc;
use mios_node::heartbeat::PeerHealth;
use mios_node::node::{
    parse_proc_meminfo_available_kb, sweep_peer_routes, MiOSNode, NodeConfig, RouteSweepEvent,
};
use mios_node::overlay::TransportType;
use mios_node::protocol::{
    Frame, HeartbeatPayload, MessageType, StateAckPayload, StateSyncPayload, TaskOffloadPayload,
    TaskResultPayload,
};
use mios_node::scheduler::TaskPriority;
use mios_node::state_sync::{StateElement, VectorClock};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

fn read_live_mem_available_kb() -> u32 {
    let content = fs::read_to_string("/proc/meminfo").expect("read /proc/meminfo");
    parse_proc_meminfo_available_kb(&content).expect("MemAvailable line present")
}

fn test_config(
    bind_addr: std::net::SocketAddr,
    broadcast_addr: std::net::SocketAddr,
    state_path: String,
) -> NodeConfig {
    NodeConfig {
        bind_addr,
        broadcast_addr,
        heartbeat_interval: Duration::from_secs(60),
        gossip_interval: Duration::from_secs(60),
        degraded_threshold: Duration::from_secs(10),
        eviction_threshold: Duration::from_secs(15),
        state_path,
        compaction_interval: Duration::from_secs(3600),
        tombstone_ttl: Duration::from_secs(86400),
        announce_interval: Duration::from_secs(60),
        announce_max_age: Duration::from_secs(90),
        scheduler_workers: 2,
        max_queued_tasks: 64,
        route_fail_strikes: 3,
        route_recovery_dwell: Duration::from_secs(120),
        route_recovery_strikes: 3,
        proc_stat_path: PathBuf::from("/proc/stat"),
        proc_meminfo_path: PathBuf::from("/proc/meminfo"),
        overlay_endpoints: HashMap::new(),
        probe_local_overlay: false,
    }
}

#[tokio::test]
async fn heartbeat_reports_measured_metrics_over_loopback() {
    let dir_a = tempfile::tempdir().unwrap();
    let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let rx_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr_a = sock_a.local_addr().unwrap();
    let addr_rx = rx_sock.local_addr().unwrap();

    // Seed deterministic /proc/stat snapshot 0 (idle=900, total=1000).
    let proc_stat_path = dir_a.path().join("proc_stat");
    let proc_stat_tmp = dir_a.path().join("proc_stat.tmp");
    fs::write(&proc_stat_path, "cpu  100 0 0 900 0 0 0 0 0 0\n").unwrap();

    let mut cfg_a = test_config(
        addr_a,
        addr_rx,
        dir_a
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_a.heartbeat_interval = Duration::from_millis(100);
    cfg_a.proc_stat_path = proc_stat_path.clone();

    let node_a = Arc::new(MiOSNode::with_config(101, cfg_a).unwrap());
    let task_a = {
        let n = node_a.clone();
        let s = sock_a.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    let deadline = tokio::time::Instant::now() + Duration::from_millis(750);
    let mut buf = vec![0u8; 4096];
    let mut heartbeats: Vec<HeartbeatPayload> = Vec::new();
    let mut advanced_stat = false;

    while tokio::time::Instant::now() < deadline && heartbeats.len() < 3 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, rx_sock.recv_from(&mut buf)).await {
            Ok(Ok((len, _))) => {
                if let Ok(frame) = Frame::decode(&buf[..len]) {
                    if frame.header.msg_type == MessageType::Heartbeat
                        && frame.header.node_id == 101
                    {
                        let payload: HeartbeatPayload =
                            serde_json::from_slice(&frame.payload).expect("valid heartbeat JSON");
                        heartbeats.push(payload);
                        if !advanced_stat {
                            // Advance /proc/stat delta: busy +80, idle +20, total +100 -> 80% CPU.
                            fs::write(&proc_stat_tmp, "cpu  180 0 0 920 0 0 0 0 0 0\n").unwrap();
                            fs::rename(&proc_stat_tmp, &proc_stat_path).unwrap();
                            advanced_stat = true;
                        }
                    }
                }
            }
            Ok(Err(e)) => panic!("udp recv error: {e}"),
            Err(_) => break,
        }
    }

    task_a.abort();

    assert!(
        heartbeats.len() >= 3,
        "expected at least 3 heartbeat frames within 750ms at 100ms interval, got {}",
        heartbeats.len()
    );

    let live_mem_kb = read_live_mem_available_kb();
    let sample_hb = &heartbeats[1];
    assert!(
        sample_hb.mem_available_kb > 0,
        "expected measured MemAvailable > 0 KB"
    );
    let tolerance = (live_mem_kb as i64 / 4).max(256_000);
    let diff = (sample_hb.mem_available_kb as i64 - live_mem_kb as i64).abs();
    assert!(
        diff <= tolerance,
        "heartbeat mem_available_kb ({}) did not match live /proc/meminfo ({}) within {} KB",
        sample_hb.mem_available_kb,
        live_mem_kb,
        tolerance
    );

    let observed_cpu: Vec<u8> = heartbeats.iter().map(|h| h.cpu_load_pct).collect();
    assert!(
        heartbeats
            .iter()
            .any(|h| (79..=81).contains(&h.cpu_load_pct) && h.cpu_load_pct != 15),
        "expected computed cpu_load_pct near 80% (not hardcoded 15%), got {:?}",
        observed_cpu
    );
}

#[tokio::test]
async fn peer_health_transitions_healthy_degraded_evicted_and_readmitted() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_a = sock_a.local_addr().unwrap();
    let addr_b = sock_b.local_addr().unwrap();

    let mut cfg_a = test_config(
        addr_a,
        addr_b,
        dir_a
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_a.heartbeat_interval = Duration::from_secs(1);
    cfg_a.degraded_threshold = Duration::from_secs(2);
    cfg_a.eviction_threshold = Duration::from_secs(3);

    let mut cfg_b = test_config(
        addr_b,
        addr_a,
        dir_b
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_b.heartbeat_interval = Duration::from_secs(1);
    cfg_b.degraded_threshold = Duration::from_secs(2);
    cfg_b.eviction_threshold = Duration::from_secs(3);

    let node_a = Arc::new(MiOSNode::with_config(101, cfg_a).unwrap());
    let node_b = Arc::new(MiOSNode::with_config(202, cfg_b).unwrap());

    let task_a = {
        let n = node_a.clone();
        let s = sock_a.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };
    let task_b = {
        let n = node_b.clone();
        let s = sock_b.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    // 1. Wait until node A sees peer 202 as Healthy.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let ok = {
            let mon = node_a.heartbeat_monitor.lock().unwrap();
            mon.peer_count() == 1
                && mon
                    .get_peer(202)
                    .is_some_and(|p| p.status == PeerHealth::Healthy)
        };
        if ok {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for peer 202 to be registered Healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Stop node B heartbeats.
    task_b.abort();

    // 2. Peer transitions to Degraded after degraded_threshold (2s).
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let degraded = {
            let mon = node_a.heartbeat_monitor.lock().unwrap();
            let rt = node_a.routing_table.lock().unwrap();
            mon.get_peer(202)
                .is_some_and(|p| p.status == PeerHealth::Degraded)
                && rt.get(&202).is_some_and(|p| p.is_degraded)
        };
        if degraded {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for peer 202 to become Degraded"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 3. Peer is evicted after eviction_threshold (3s).
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let evicted = {
            let mon = node_a.heartbeat_monitor.lock().unwrap();
            let rt = node_a.routing_table.lock().unwrap();
            mon.get_peer(202).is_none() && mon.peer_count() == 0 && rt.get(&202).is_none()
        };
        if evicted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for peer 202 to be evicted"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 4. Fresh heartbeat re-admits peer 202 as Healthy, and last_seen_secs uses local monotonic
    // clock rather than sender uptime_secs.
    let probe_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let hb = HeartbeatPayload {
        uptime_secs: 999_999,
        cpu_load_pct: 12,
        mem_available_kb: 1_024_000,
        active_tasks: 0,
    };
    let frame = Frame::new(
        MessageType::Heartbeat,
        202,
        serde_json::to_vec(&hb).unwrap(),
    );
    probe_sock
        .send_to(&frame.encode().unwrap(), addr_a)
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let readmitted = {
            let mon = node_a.heartbeat_monitor.lock().unwrap();
            let rt = node_a.routing_table.lock().unwrap();
            mon.get_peer(202)
                .is_some_and(|p| p.status == PeerHealth::Healthy && p.last_seen_secs < 999_999)
                && rt
                    .get(&202)
                    .is_some_and(|p| !p.is_degraded && p.last_seen_secs < 999_999)
        };
        if readmitted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for peer 202 to be re-admitted Healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    task_a.abort();
}

async fn send_state_sync_and_expect_ack(
    peer_sock: &UdpSocket,
    target: std::net::SocketAddr,
    sender_id: u32,
    mutations: Vec<StateElement>,
) -> StateAckPayload {
    let payload = StateSyncPayload {
        vector_clock: VectorClock::new(),
        mutations,
    };
    let frame = Frame::new(
        MessageType::StateSync,
        sender_id,
        serde_json::to_vec(&payload).unwrap(),
    );
    peer_sock
        .send_to(&frame.encode().unwrap(), target)
        .await
        .unwrap();

    let mut buf = vec![0u8; 4096];
    let (len, _) = tokio::time::timeout(Duration::from_secs(2), peer_sock.recv_from(&mut buf))
        .await
        .expect("timed out waiting for StateAck")
        .unwrap();
    let ack_frame = Frame::decode(&buf[..len]).expect("valid StateAck frame header + CRC32");
    assert_eq!(ack_frame.header.msg_type, MessageType::StateAck);
    serde_json::from_slice(&ack_frame.payload).expect("valid StateAck JSON")
}

#[tokio::test]
async fn state_persistence_wal_replay_compaction_and_empty_probe_over_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("nested").join("node").join("state.json");
    let state_path_str = state_path.to_str().unwrap().to_string();
    let peer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    // --- Phase 1: Empty miosd probe contract + WAL replay BEFORE compaction ---
    let sock_1 = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_1 = sock_1.local_addr().unwrap();
    let node_1 = Arc::new(
        MiOSNode::with_config(101, test_config(addr_1, addr_1, state_path_str.clone())).unwrap(),
    );
    let task_1 = {
        let n = node_1.clone();
        let s = sock_1.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    // miosd empty StateSync probe (node_id = 0, mutations: []) must return valid StateAck JSON.
    let probe_ack = send_state_sync_and_expect_ack(&peer_sock, addr_1, 0, vec![]).await;
    assert_eq!(probe_ack.node_id, 101);
    assert_eq!(probe_ack.applied_count, 0);

    let now_ns = Utc::now().timestamp_nanos_opt().unwrap() as u64;
    let ack1 = send_state_sync_and_expect_ack(
        &peer_sock,
        addr_1,
        202,
        vec![StateElement {
            key: "k.live".to_string(),
            value: b"persist-before-compact".to_vec(),
            timestamp_ns: now_ns,
            originating_node_id: 202,
            is_deleted: false,
        }],
    )
    .await;
    assert_eq!(ack1.node_id, 101);
    assert_eq!(ack1.applied_count, 1);

    task_1.abort();
    assert!(
        !state_path.exists(),
        "snapshot should not exist before compaction interval fires"
    );

    // Restart node 101 before compaction: WAL must replay k.live.
    let node_2 = Arc::new(
        MiOSNode::with_config(101, test_config(addr_1, addr_1, state_path_str.clone())).unwrap(),
    );
    assert_eq!(
        node_2.state_store.lock().unwrap().get("k.live"),
        Some(&b"persist-before-compact".to_vec())
    );
    drop(node_2);

    // --- Phase 2: Periodic compaction writes snapshot and purges aged tombstone ---
    let sock_3 = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_3 = sock_3.local_addr().unwrap();
    let mut cfg_3 = test_config(addr_3, addr_3, state_path_str.clone());
    cfg_3.compaction_interval = Duration::from_millis(100);
    cfg_3.tombstone_ttl = Duration::from_secs(1);

    let node_3 = Arc::new(MiOSNode::with_config(101, cfg_3).unwrap());
    let task_3 = {
        let n = node_3.clone();
        let s = sock_3.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    let ack2 = send_state_sync_and_expect_ack(
        &peer_sock,
        addr_3,
        202,
        vec![
            StateElement {
                key: "k.live2".to_string(),
                value: b"after-compact".to_vec(),
                timestamp_ns: now_ns + 1,
                originating_node_id: 202,
                is_deleted: false,
            },
            StateElement {
                key: "k.dead".to_string(),
                value: Vec::new(),
                timestamp_ns: 1_000_000_000, // far older than 1s tombstone TTL
                originating_node_id: 202,
                is_deleted: true,
            },
        ],
    )
    .await;
    assert_eq!(ack2.applied_count, 2);

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let compacted = state_path.exists()
            && !node_3
                .state_store
                .lock()
                .unwrap()
                .replicable_elements()
                .iter()
                .any(|e| e.key == "k.dead");
        if compacted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for compaction snapshot and tombstone purge"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    task_3.abort();

    // Restart node 101 after compaction: both live keys survive, aged tombstone is gone.
    let node_4 =
        Arc::new(MiOSNode::with_config(101, test_config(addr_3, addr_3, state_path_str)).unwrap());
    let store_4 = node_4.state_store.lock().unwrap();
    assert_eq!(
        store_4.get("k.live"),
        Some(&b"persist-before-compact".to_vec())
    );
    assert_eq!(store_4.get("k.live2"), Some(&b"after-compact".to_vec()));
    assert!(!store_4
        .replicable_elements()
        .iter()
        .any(|e| e.key == "k.dead"));
}

#[tokio::test]
async fn capabilities_announce_registers_and_evicts_over_loopback() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_a = sock_a.local_addr().unwrap();
    let addr_b = sock_b.local_addr().unwrap();

    let mut cfg_a = test_config(
        addr_a,
        addr_b,
        dir_a
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_a.announce_interval = Duration::from_millis(50);

    let mut cfg_b = test_config(
        addr_b,
        addr_a,
        dir_b
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_b.heartbeat_interval = Duration::from_millis(200);
    cfg_b.announce_max_age = Duration::from_secs(1);

    let node_a = Arc::new(MiOSNode::with_config(101, cfg_a).unwrap());
    let node_b = Arc::new(MiOSNode::with_config(202, cfg_b).unwrap());

    let task_a = {
        let n = node_a.clone();
        let s = sock_a.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };
    let task_b = {
        let n = node_b.clone();
        let s = sock_b.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    let deadline = Instant::now() + Duration::from_secs(3);
    let announce = loop {
        if let Some(a) = node_b.capability_registry.get_announce(101) {
            break a;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for NodeAnnounce from node 101"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };

    assert_eq!(announce.node_id, 101);
    assert!(!announce.hostname.is_empty());
    assert!(announce.capabilities.hardware.cpu_cores >= 1);
    assert!(announce.capabilities.hardware.ram_total_kb > 0);
    let eligible = node_b
        .capability_registry
        .find_eligible_nodes(1, 0, true, false, false, false);
    assert!(eligible.contains(&101));

    // Stop node A announcements and verify sweep evicts stale entry after announce_max_age (1s).
    task_a.abort();
    let evict_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if node_b.capability_registry.get_announce(101).is_none() {
            break;
        }
        assert!(
            Instant::now() < evict_deadline,
            "timed out waiting for stale NodeAnnounce eviction for node 101"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    task_b.abort();
}

async fn send_task_offload(
    sock: &UdpSocket,
    target: std::net::SocketAddr,
    sender_id: u32,
    task_id: u64,
    input: &[u8],
    priority: Option<u8>,
) {
    let payload = TaskOffloadPayload {
        task_id,
        tier: 1,
        target_arch: 0,
        memory_limit_bytes: 32 * 1024 * 1024,
        execution_timeout_ms: 5000,
        code_bytes: mios_node::sandbox::wasm::ECHO_MODULE.to_vec(),
        input_data: input.to_vec(),
        signature: None,
        public_key: None,
        priority,
    };
    let frame = Frame::new(
        MessageType::TaskOffload,
        sender_id,
        serde_json::to_vec(&payload).unwrap(),
    );
    sock.send_to(&frame.encode().unwrap(), target)
        .await
        .unwrap();
}

async fn recv_task_result(sock: &UdpSocket) -> TaskResultPayload {
    let mut buf = vec![0u8; 65535];
    let (len, _) = tokio::time::timeout(Duration::from_secs(3), sock.recv_from(&mut buf))
        .await
        .expect("timed out waiting for TaskResult")
        .unwrap();
    let frame = Frame::decode(&buf[..len]).expect("valid TaskResult frame header + CRC32");
    assert_eq!(frame.header.msg_type, MessageType::TaskResult);
    serde_json::from_slice(&frame.payload).expect("valid TaskResult JSON")
}

#[tokio::test]
async fn task_offload_executes_through_scheduler_over_loopback() {
    let dir_b = tempfile::tempdir().unwrap();
    let sock_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_b = sock_b.local_addr().unwrap();

    let node_b = Arc::new(
        MiOSNode::with_config(
            202,
            test_config(
                addr_b,
                addr_b,
                dir_b
                    .path()
                    .join("state.json")
                    .to_str()
                    .unwrap()
                    .to_string(),
            ),
        )
        .unwrap(),
    );
    let task_b = {
        let n = node_b.clone();
        let s = sock_b.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    send_task_offload(&sock_a, addr_b, 101, 1001, b"hello-sched", None).await;
    let res = recv_task_result(&sock_a).await;
    assert_eq!(res.task_id, 1001);
    assert!(res.success, "Task execution failed: {:?}", res.error_msg);
    assert_eq!(res.output_data, b"hello-sched");

    let stats = node_b.scheduler.get_stats();
    assert!(
        stats.tasks_ingested >= 1,
        "expected tasks_ingested >= 1, got {}",
        stats.tasks_ingested
    );
    assert!(
        stats.tasks_executed_local >= 1,
        "expected tasks_executed_local >= 1, got {}",
        stats.tasks_executed_local
    );
    assert_eq!(node_b.active_tasks.load(Ordering::Relaxed), 0);

    task_b.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_offload_priority_orders_critical_before_low_over_loopback() {
    let dir_b = tempfile::tempdir().unwrap();
    let sock_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_b = sock_b.local_addr().unwrap();

    let mut cfg_b = test_config(
        addr_b,
        addr_b,
        dir_b
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_b.scheduler_workers = 1;

    let node_b = Arc::new(MiOSNode::with_config(202, cfg_b).unwrap());
    let task_b = {
        let n = node_b.clone();
        let s = sock_b.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    // Wait briefly so node_b's gossip t=0 tick finishes before we hold state_store.
    tokio::time::sleep(Duration::from_millis(25)).await;

    // Hold state_store on a dedicated OS thread so the single worker pops task 1 (blocker)
    // and waits in spawn_blocking without blocking the UDP receive loop or Tokio workers.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let lock_store = node_b.state_store.clone();
    let lock_thread = std::thread::spawn(move || {
        let _guard = lock_store.lock().unwrap();
        let _ = locked_tx.send(());
        let _ = release_rx.recv();
    });
    locked_rx.recv().unwrap();

    send_task_offload(&sock_a, addr_b, 101, 1, b"blocker", Some(2)).await;

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_b.active_tasks.load(Ordering::Relaxed) == 1
            && node_b.scheduler.total_queue_depth() == 0
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for single worker to pick up blocker task"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Enqueue Low first, then Critical while worker 0 is occupied.
    send_task_offload(
        &sock_a,
        addr_b,
        101,
        10,
        b"low",
        Some(TaskPriority::Low.as_u8()),
    )
    .await;
    send_task_offload(
        &sock_a,
        addr_b,
        101,
        20,
        b"critical",
        Some(TaskPriority::Critical.as_u8()),
    )
    .await;

    let queue_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_b.scheduler.total_queue_depth() == 2 {
            break;
        }
        assert!(
            Instant::now() < queue_deadline,
            "timed out waiting for both Low and Critical tasks to queue"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let _ = release_tx.send(());
    lock_thread.join().unwrap();

    let r1 = recv_task_result(&sock_a).await;
    let r2 = recv_task_result(&sock_a).await;
    let r3 = recv_task_result(&sock_a).await;
    assert_eq!(vec![r1.task_id, r2.task_id, r3.task_id], vec![1, 20, 10]);
    assert_eq!(r2.output_data, b"critical");
    assert_eq!(r3.output_data, b"low");
    assert_eq!(node_b.active_tasks.load(Ordering::Relaxed), 0);

    task_b.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_offload_rejects_with_failed_result_when_queue_full() {
    let dir_b = tempfile::tempdir().unwrap();
    let sock_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_b = sock_b.local_addr().unwrap();

    let mut cfg_b = test_config(
        addr_b,
        addr_b,
        dir_b
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_b.scheduler_workers = 1;
    cfg_b.max_queued_tasks = 2;

    let node_b = Arc::new(MiOSNode::with_config(202, cfg_b).unwrap());
    let task_b = {
        let n = node_b.clone();
        let s = sock_b.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    tokio::time::sleep(Duration::from_millis(25)).await;

    // Hold state_store so worker 0 blocks inside task 1 while we fill the queue to capacity.
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let lock_store = node_b.state_store.clone();
    let lock_thread = std::thread::spawn(move || {
        let _guard = lock_store.lock().unwrap();
        let _ = locked_tx.send(());
        let _ = release_rx.recv();
    });
    locked_rx.recv().unwrap();

    send_task_offload(&sock_a, addr_b, 101, 1, b"blocker", Some(2)).await;

    let pop_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_b.active_tasks.load(Ordering::Relaxed) == 1
            && node_b.scheduler.total_queue_depth() == 0
        {
            break;
        }
        assert!(
            Instant::now() < pop_deadline,
            "timed out waiting for worker 0 to pick up blocker task"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Fill both queue slots.
    send_task_offload(&sock_a, addr_b, 101, 10, b"slot-1", None).await;
    send_task_offload(&sock_a, addr_b, 101, 20, b"slot-2", None).await;

    let fill_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_b.scheduler.total_queue_depth() == 2 {
            break;
        }
        assert!(
            Instant::now() < fill_deadline,
            "timed out waiting for queue to fill to capacity 2"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Third queued task must be rejected immediately with a failed TaskResultPayload.
    send_task_offload(&sock_a, addr_b, 101, 30, b"overflow", Some(0)).await;
    let rejected = recv_task_result(&sock_a).await;
    assert_eq!(rejected.task_id, 30);
    assert!(!rejected.success);
    assert_eq!(rejected.exit_code, -1);
    assert!(
        rejected
            .error_msg
            .as_deref()
            .is_some_and(|m| m.contains("queue full")),
        "expected queue-full error message, got {:?}",
        rejected.error_msg
    );
    assert_eq!(node_b.scheduler.get_stats().tasks_rejected, 1);
    assert_eq!(node_b.scheduler.total_queue_depth(), 2);
    assert_eq!(node_b.active_tasks.load(Ordering::Relaxed), 3);

    // Release blocker and confirm tasks 1, 10, and 20 all complete cleanly.
    let _ = release_tx.send(());
    lock_thread.join().unwrap();

    let mut completed = vec![
        recv_task_result(&sock_a).await,
        recv_task_result(&sock_a).await,
        recv_task_result(&sock_a).await,
    ];
    for r in &completed {
        assert!(
            r.success,
            "expected queued task {} to succeed: {:?}",
            r.task_id, r.error_msg
        );
    }
    completed.sort_by_key(|r| r.task_id);
    assert_eq!(
        completed.iter().map(|r| r.task_id).collect::<Vec<_>>(),
        vec![1, 10, 20]
    );
    assert_eq!(node_b.active_tasks.load(Ordering::Relaxed), 0);

    // Queue must accept new work once drained.
    send_task_offload(&sock_a, addr_b, 101, 40, b"after-drain", None).await;
    let r40 = recv_task_result(&sock_a).await;
    assert_eq!(r40.task_id, 40);
    assert!(r40.success);
    assert_eq!(r40.output_data, b"after-drain");
    assert_eq!(node_b.active_tasks.load(Ordering::Relaxed), 0);

    task_b.abort();
}

#[test]
fn task_offload_json_without_priority_defaults_to_normal() {
    let legacy_json = r#"{
        "task_id": 77,
        "tier": 1,
        "target_arch": 0,
        "memory_limit_bytes": 1024,
        "execution_timeout_ms": 500,
        "code_bytes": [],
        "input_data": [1, 2, 3],
        "signature": null,
        "public_key": null
    }"#;
    let decoded: TaskOffloadPayload =
        serde_json::from_str(legacy_json).expect("legacy TaskOffloadPayload JSON must deserialize");
    assert_eq!(decoded.task_id, 77);
    assert_eq!(decoded.priority, None);
    let mapped = decoded
        .priority
        .and_then(TaskPriority::from_u8)
        .unwrap_or(TaskPriority::Normal);
    assert_eq!(mapped, TaskPriority::Normal);

    // Unknown out-of-range priority also falls back cleanly to Normal.
    let unknown = Some(99u8)
        .and_then(TaskPriority::from_u8)
        .unwrap_or(TaskPriority::Normal);
    assert_eq!(unknown, TaskPriority::Normal);
}

#[tokio::test]
async fn multi_transport_router_fails_over_lan_to_tailscale_over_loopback() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    // Toggleable LAN broadcast relays: drop all packets when `lan_up` is false.
    let lan_a_to_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let lan_b_to_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());

    let addr_a = sock_a.local_addr().unwrap();
    let addr_b = sock_b.local_addr().unwrap();
    let lan_a_to_b_addr = lan_a_to_b.local_addr().unwrap();
    let lan_b_to_a_addr = lan_b_to_a.local_addr().unwrap();

    let lan_up = Arc::new(AtomicBool::new(true));
    let proxy_1 = {
        let sock = lan_a_to_b.clone();
        let up = lan_up.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65535];
            while let Ok((len, from)) = sock.recv_from(&mut buf).await {
                if !up.load(Ordering::Acquire) {
                    continue;
                }
                let dst = if from == addr_a { addr_b } else { addr_a };
                let _ = sock.send_to(&buf[..len], dst).await;
            }
        })
    };
    let proxy_2 = {
        let sock = lan_b_to_a.clone();
        let up = lan_up.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65535];
            while let Ok((len, from)) = sock.recv_from(&mut buf).await {
                if !up.load(Ordering::Acquire) {
                    continue;
                }
                let dst = if from == addr_b { addr_a } else { addr_b };
                let _ = sock.send_to(&buf[..len], dst).await;
            }
        })
    };

    let mut cfg_a = test_config(
        addr_a,
        lan_a_to_b_addr,
        dir_a
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_a.heartbeat_interval = Duration::from_millis(60);
    cfg_a.announce_interval = Duration::from_millis(60);
    cfg_a.gossip_interval = Duration::from_millis(60);
    cfg_a.route_fail_strikes = 3;
    cfg_a
        .overlay_endpoints
        .insert(TransportType::Tailscale, addr_a);

    let mut cfg_b = test_config(
        addr_b,
        lan_b_to_a_addr,
        dir_b
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_b.heartbeat_interval = Duration::from_millis(60);
    cfg_b.announce_interval = Duration::from_millis(60);
    cfg_b.gossip_interval = Duration::from_millis(60);
    cfg_b.route_fail_strikes = 3;
    cfg_b
        .overlay_endpoints
        .insert(TransportType::Tailscale, addr_b);

    let node_a = Arc::new(MiOSNode::with_config(101, cfg_a).unwrap());
    let node_b = Arc::new(MiOSNode::with_config(202, cfg_b).unwrap());

    // No manual register_peer call: both nodes must discover LAN + Tailscale endpoints on the wire.
    let task_a = {
        let n = node_a.clone();
        let s = sock_a.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };
    let task_b = {
        let n = node_b.clone();
        let s = sock_b.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    let learn_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_a.router.has_overlay_route(202)
            && matches!(
                node_a.router.select_route(202),
                Ok((TransportType::LanBroadcast, ref ep)) if ep == &lan_b_to_a_addr.to_string()
            )
            && node_b.router.has_overlay_route(101)
        {
            break;
        }
        assert!(
            Instant::now() < learn_deadline,
            "timed out waiting for automatic LAN + Tailscale route discovery via Heartbeat/NodeAnnounce"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Cut the LAN path completely.
    lan_up.store(false, Ordering::Release);

    let failover_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_a.router.is_peer_partitioned(202) {
            break;
        }
        assert!(
            Instant::now() < failover_deadline,
            "timed out waiting for peer 202 LAN failover to Tailscale"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let (failover_transport, failover_ep) = node_a.router.select_route(202).unwrap();
    assert_eq!(failover_transport, TransportType::Tailscale);
    assert_eq!(failover_ep, addr_b.to_string());

    // Without calling send_to_peer from the test, Node A's own daemon gossip loop must deliver
    // state mutations to Node B over the discovered Tailscale endpoint.
    node_a
        .state_store
        .lock()
        .unwrap()
        .set("k.failover-gossip".to_string(), b"via-overlay".to_vec());

    let gossip_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let got = node_b
            .state_store
            .lock()
            .unwrap()
            .get("k.failover-gossip")
            .cloned();
        if got.as_deref() == Some(b"via-overlay".as_slice()) {
            break;
        }
        assert!(
            Instant::now() < gossip_deadline,
            "timed out waiting for daemon gossip over Tailscale after LAN cut (got {got:?})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Node A's own Heartbeat loop must also reach Node B directly over Tailscale (src == addr_a).
    let hb_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let on_overlay = node_b
            .routing_table
            .lock()
            .unwrap()
            .get(&101)
            .is_some_and(|p| p.addr == addr_a);
        if on_overlay {
            break;
        }
        assert!(
            Instant::now() < hb_deadline,
            "timed out waiting for Node A Heartbeat directly over Tailscale endpoint"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    task_a.abort();
    task_b.abort();
    proxy_1.abort();
    proxy_2.abort();
}

#[tokio::test]
async fn lan_partition_without_overlay_route_does_not_fail_over() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let lan_relay = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_a = sock_a.local_addr().unwrap();
    let addr_b = sock_b.local_addr().unwrap();
    let relay_addr = lan_relay.local_addr().unwrap();

    let lan_up = Arc::new(AtomicBool::new(true));
    let proxy = {
        let sock = lan_relay.clone();
        let up = lan_up.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 65535];
            while let Ok((len, from)) = sock.recv_from(&mut buf).await {
                if !up.load(Ordering::Acquire) {
                    continue;
                }
                let dst = if from == addr_b { addr_a } else { addr_b };
                let _ = sock.send_to(&buf[..len], dst).await;
            }
        })
    };

    let mut cfg_a = test_config(
        addr_a,
        relay_addr,
        dir_a
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_a.heartbeat_interval = Duration::from_millis(60);
    cfg_a.route_fail_strikes = 3;

    let mut cfg_b = test_config(
        addr_b,
        relay_addr,
        dir_b
            .path()
            .join("state.json")
            .to_str()
            .unwrap()
            .to_string(),
    );
    cfg_b.heartbeat_interval = Duration::from_millis(60);
    cfg_b.announce_interval = Duration::from_millis(60);
    // Node B has no overlay endpoints configured and local overlay probing is disabled.

    let node_a = Arc::new(MiOSNode::with_config(101, cfg_a).unwrap());
    let node_b = Arc::new(MiOSNode::with_config(202, cfg_b).unwrap());

    let task_a = {
        let n = node_a.clone();
        let s = sock_a.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };
    let task_b = {
        let n = node_b.clone();
        let s = sock_b.clone();
        tokio::spawn(async move {
            let _ = n.run_with_socket(s).await;
        })
    };

    let learn_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_a.router.has_peer(202) && node_a.capability_registry.get_announce(202).is_some() {
            break;
        }
        assert!(
            Instant::now() < learn_deadline,
            "timed out waiting for peer 202 LAN heartbeat and NodeAnnounce"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(!node_a.router.has_overlay_route(202));
    lan_up.store(false, Ordering::Release);

    let part_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if node_a.router.is_peer_partitioned(202) {
            break;
        }
        assert!(
            Instant::now() < part_deadline,
            "timed out waiting for peer 202 LAN partition detection"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(
        node_a.router.select_route(202).unwrap(),
        (TransportType::LanBroadcast, relay_addr.to_string())
    );

    // Direct check of sweep_peer_routes: emits PartitionedNoOverlay, never FailedOver.
    let router =
        mios_node::overlay::MultiTransportRouter::new(Some(mios_node::overlay::HysteresisConfig {
            fail_strikes_threshold: 2,
            recovery_dwell_ms: 1000,
            recovery_strikes_threshold: 2,
        }));
    let mut lan_only = HashMap::new();
    lan_only.insert(TransportType::LanBroadcast, relay_addr.to_string());
    router.register_peer(303, lan_only);
    router.record_heartbeat(303, TransportType::LanBroadcast, 0, 10);
    assert!(sweep_peer_routes(&router, 60, 100).is_empty());
    let events = sweep_peer_routes(&router, 60, 200);
    assert_eq!(
        events,
        vec![RouteSweepEvent::PartitionedNoOverlay { peer_id: 303 }]
    );

    task_a.abort();
    task_b.abort();
    proxy.abort();
}

#[tokio::test]
async fn state_wal_truncated_last_line_recovers_and_keeps_valid_entries() {
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("node").join("state.json");
    let log_path = dir.path().join("node").join("state.json.log");
    fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    let state_path_str = state_path.to_str().unwrap().to_string();

    let now_ns = Utc::now().timestamp_nanos_opt().unwrap() as u64;
    let valid_elem = StateElement {
        key: "k.before-powerloss".to_string(),
        value: b"survives-cut".to_vec(),
        timestamp_ns: now_ns,
        originating_node_id: 101,
        is_deleted: false,
    };
    let valid_line = serde_json::to_string(&valid_elem).unwrap();
    // Simulate power loss mid-write: cut-off JSON with no closing quote/brace and no trailing newline.
    let truncated_tail = "{\"key\":\"k.partial\",\"value\":[1,2";
    fs::write(&log_path, format!("{valid_line}\n{truncated_tail}")).unwrap();

    let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    let node = MiOSNode::with_config(101, test_config(addr, addr, state_path_str.clone()))
        .expect("startup must recover from truncated last WAL line");
    assert_eq!(
        node.state_store.lock().unwrap().get("k.before-powerloss"),
        Some(&b"survives-cut".to_vec())
    );
    assert_eq!(node.state_store.lock().unwrap().get("k.partial"), None);

    // Subsequent write + second restart must succeed without concatenating onto the old tail.
    node.state_store
        .lock()
        .unwrap()
        .set("k.after-recovery".to_string(), b"clean-append".to_vec());
    drop(node);

    let node_restarted = MiOSNode::with_config(101, test_config(addr, addr, state_path_str))
        .expect("second restart after recovery must succeed cleanly");
    let store = node_restarted.state_store.lock().unwrap();
    assert_eq!(
        store.get("k.before-powerloss"),
        Some(&b"survives-cut".to_vec())
    );
    assert_eq!(
        store.get("k.after-recovery"),
        Some(&b"clean-append".to_vec())
    );
}

#[tokio::test]
async fn state_corrupt_snapshot_is_quarantined_and_replays_wal() {
    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("node").join("state.json");
    let log_path = dir.path().join("node").join("state.json.log");
    let corrupt_path = dir.path().join("node").join("state.json.corrupt");
    fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    let state_path_str = state_path.to_str().unwrap().to_string();

    let corrupt_bytes = b"{corrupt json";
    fs::write(&state_path, corrupt_bytes).unwrap();

    let now_ns = Utc::now().timestamp_nanos_opt().unwrap() as u64;
    let wal_elem = StateElement {
        key: "k.from-wal".to_string(),
        value: b"replayed".to_vec(),
        timestamp_ns: now_ns,
        originating_node_id: 101,
        is_deleted: false,
    };
    fs::write(
        &log_path,
        format!("{}\n", serde_json::to_string(&wal_elem).unwrap()),
    )
    .unwrap();

    let addr: std::net::SocketAddr = "127.0.0.1:0".parse().unwrap();
    let node = MiOSNode::with_config(101, test_config(addr, addr, state_path_str))
        .expect("startup must quarantine corrupt state.json and continue");
    assert_eq!(
        node.state_store.lock().unwrap().get("k.from-wal"),
        Some(&b"replayed".to_vec())
    );
    assert!(
        corrupt_path.exists(),
        "corrupt snapshot must be quarantined at {:?}",
        corrupt_path
    );
    assert_eq!(fs::read(&corrupt_path).unwrap(), corrupt_bytes);
    assert!(
        !state_path.exists(),
        "original corrupt snapshot path must be moved aside"
    );
}
