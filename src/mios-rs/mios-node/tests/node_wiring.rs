// AI-hint: Loopback integration tests verifying live wiring of MiOSNode daemon behaviors.
// AI-related: src/mios-rs/mios-node/src/node.rs, src/mios-rs/mios-node/src/heartbeat.rs, src/mios-rs/mios-node/src/state_sync.rs

use mios_node::node::{parse_proc_meminfo_available_kb, MiOSNode, NodeConfig};
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

fn read_live_mem_available_kb() -> u32 {
    let content = fs::read_to_string("/proc/meminfo").expect("read /proc/meminfo");
    parse_proc_meminfo_available_kb(&content).expect("MemAvailable line present")
}

#[tokio::test]
async fn heartbeat_reports_measured_metrics_over_loopback() {
    let sock_a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let sock_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr_a = sock_a.local_addr().unwrap();
    let addr_b = sock_b.local_addr().unwrap();

    let node_a = Arc::new(
        MiOSNode::with_config(
            101,
            NodeConfig {
                bind_addr: addr_a,
                broadcast_addr: addr_b,
                heartbeat_interval: Duration::from_millis(50),
                gossip_interval: Duration::from_secs(60),
            },
        )
        .unwrap(),
    );
    let node_b = Arc::new(
        MiOSNode::with_config(
            202,
            NodeConfig {
                bind_addr: addr_b,
                broadcast_addr: addr_a,
                heartbeat_interval: Duration::from_secs(60),
                gossip_interval: Duration::from_secs(60),
            },
        )
        .unwrap(),
    );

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
    let peer = loop {
        if let Some(p) = node_b.routing_table.lock().unwrap().get(&101).cloned() {
            break p;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for heartbeat from node 101"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    task_a.abort();
    task_b.abort();

    let live_mem_kb = read_live_mem_available_kb();
    assert!(
        peer.mem_available_kb > 0,
        "expected measured MemAvailable > 0 KB"
    );
    let tolerance = (live_mem_kb as i64 / 4).max(256_000);
    let diff = (peer.mem_available_kb as i64 - live_mem_kb as i64).abs();
    assert!(
        diff <= tolerance,
        "heartbeat mem_available_kb ({}) did not match live /proc/meminfo ({}) within {} KB",
        peer.mem_available_kb,
        live_mem_kb,
        tolerance
    );
    assert!(
        peer.cpu_load_pct <= 100,
        "cpu_load_pct out of range: {}",
        peer.cpu_load_pct
    );
}
