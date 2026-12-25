// AI-hint: mios-node device layer: GPIO/I2C hardware abstraction with allowlists, capability advertising in Announce frames, and the /dev/watchdog integration (task_338).
// AI-related: src/mios-rs/mios-node/src/wire.rs, usr/libexec/mios/node/capabilities.py, tests/test-node.py, src/mios-rs/mios-node/src/exec.rs, usr/libexec/mios/node/hardware.py, usr/libexec/mios/node/wasm_sandbox.py, src/mios-rs/mios-node/src/node.rs

pub mod capabilities {
    //! MiOS Edge Node Capability Advertising & Telemetry Engine
    //!
    //! Encapsulates Opcode 0x02 `NodeAnnounce` payloads with CPU, RAM, GPU/VRAM telemetry,
    //! execution tiers (Wasm, Native), active mesh transports, hardware interfaces (GPIO/I2C),
    //! capability probing, and cluster capability registry.

    use crate::protocol::{Frame, MessageType};
    use anyhow::{anyhow, Result};
    use serde::{Deserialize, Serialize};
    use std::collections::HashMap;
    use std::fs;
    use std::net::{IpAddr, SocketAddr};
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    /// Host CPU and system memory telemetry.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct HardwareSpecs {
        pub cpu_arch: String,
        pub cpu_cores: u32,
        pub cpu_frequency_mhz: u32,
        pub ram_total_kb: u64,
        pub ram_available_kb: u64,
    }

    impl Default for HardwareSpecs {
        fn default() -> Self {
            Self {
                cpu_arch: std::env::consts::ARCH.to_string(),
                cpu_cores: num_cpus_detected(),
                cpu_frequency_mhz: 0,
                ram_total_kb: 0,
                ram_available_kb: 0,
            }
        }
    }

    /// GPU, VRAM, and NPU accelerator telemetry.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct VramTelemetry {
        pub gpu_vendor: String, // "NVIDIA", "AMD", "Intel", "Apple", "None"
        pub gpu_model: Option<String>,
        pub vram_total_mb: u32,
        pub vram_available_mb: u32,
        pub has_npu: bool,
    }

    impl Default for VramTelemetry {
        fn default() -> Self {
            Self {
                gpu_vendor: "None".to_string(),
                gpu_model: None,
                vram_total_mb: 0,
                vram_available_mb: 0,
                has_npu: false,
            }
        }
    }

    /// Sandboxing execution tiers supported by the edge node.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct EngineTiers {
        pub wasm_tier: bool,
        pub native_tier: bool,
        pub llm_inference: bool,
        pub supported_task_types: Vec<String>,
    }

    impl Default for EngineTiers {
        fn default() -> Self {
            Self {
                wasm_tier: true,
                native_tier: true,
                llm_inference: false,
                supported_task_types: vec![
                    "wasm".to_string(),
                    "native_elf".to_string(),
                    "crdt_sync".to_string(),
                ],
            }
        }
    }

    /// Transport network connectivity options active on the edge node.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ActiveTransports {
        pub lan_broadcast: bool,
        pub direct_tcp: bool,
        pub tailscale: bool,
        pub wireguard: bool,
        pub ble_mesh: bool,
        pub endpoints: Vec<String>,
    }

    impl Default for ActiveTransports {
        fn default() -> Self {
            Self {
                lan_broadcast: true,
                direct_tcp: true,
                tailscale: false,
                wireguard: false,
                ble_mesh: false,
                // The local endpoint is the node's SSOT port, resolved at run time.
                endpoints: crate::ssot::get("MIOS_PORTS_NODE")
                    .map(|p| vec![format!("127.0.0.1:{p}")])
                    .unwrap_or_default(),
            }
        }
    }

    /// Consolidated capabilities profile of an edge node.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
    pub struct NodeCapabilities {
        pub hardware: HardwareSpecs,
        pub vram: VramTelemetry,
        pub engines: EngineTiers,
        pub transports: ActiveTransports,
        pub has_gpio: bool,
        pub has_i2c: bool,
    }

    /// Opcode 0x02 `NodeAnnounce` full wire payload.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct NodeAnnouncePayload {
        pub node_id: u32,
        pub hostname: String,
        pub capabilities: NodeCapabilities,
        pub timestamp_utc: u64,
        pub version: String,
    }

    impl NodeAnnouncePayload {
        pub fn new(node_id: u32, hostname: String, capabilities: NodeCapabilities) -> Self {
            let now_sec = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);

            Self {
                node_id,
                hostname,
                capabilities,
                timestamp_utc: now_sec,
                version: "0.3.0".to_string(),
            }
        }

        pub fn to_frame(&self) -> Result<Frame> {
            let json_bytes = serde_json::to_vec(self)?;
            Ok(Frame::new(
                MessageType::NodeAnnounce,
                self.node_id,
                json_bytes,
            ))
        }

        pub fn from_frame(frame: &Frame) -> Result<Self> {
            if frame.header.msg_type != MessageType::NodeAnnounce {
                return Err(anyhow!(
                    "Invalid message type for NodeAnnounce: {:?}",
                    frame.header.msg_type
                ));
            }
            let payload = serde_json::from_slice(&frame.payload)?;
            Ok(payload)
        }
    }

    fn num_cpus_detected() -> u32 {
        let count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        count as u32
    }

    /// Parses the first `cpu MHz` entry from `/proc/cpuinfo` and rounds to integer MHz.
    pub fn parse_cpu_mhz_from_cpuinfo(content: &str) -> Option<u32> {
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("cpu MHz") {
                if let Some(val_str) = rest.split(':').nth(1) {
                    if let Ok(mhz) = val_str.trim().parse::<f64>() {
                        if mhz > 0.0 && mhz.is_finite() {
                            return Some(mhz.round().clamp(1.0, u32::MAX as f64) as u32);
                        }
                    }
                }
            }
        }
        None
    }

    /// Parses a cpufreq `cpuinfo_max_freq` value in kHz into integer MHz.
    pub fn parse_cpufreq_khz_to_mhz(content: &str) -> Option<u32> {
        let khz = content.trim().parse::<u64>().ok()?;
        if khz == 0 {
            return None;
        }
        Some((khz / 1000).min(u32::MAX as u64) as u32)
    }

    /// Parses `nvidia-smi --query-gpu=memory.total,memory.free --format=csv,noheader,nounits`
    /// into `(total_mb, available_mb)` using the first GPU line.
    pub fn parse_nvidia_smi_vram_mb(content: &str) -> Option<(u32, u32)> {
        let line = content.lines().find(|l| !l.trim().is_empty())?;
        let mut parts = line.split(',');
        let total = parts.next()?.trim().parse::<u64>().ok()?;
        let free = parts.next()?.trim().parse::<u64>().ok()?;
        Some((
            total.min(u32::MAX as u64) as u32,
            free.min(total).min(u32::MAX as u64) as u32,
        ))
    }

    /// Parses a byte count from `/sys/class/drm/card*/device/mem_info_vram_*` into integer MiB.
    pub fn parse_drm_vram_bytes_to_mb(content: &str) -> Option<u32> {
        let bytes = content.trim().parse::<u64>().ok()?;
        Some((bytes / (1024 * 1024)).min(u32::MAX as u64) as u32)
    }

    fn probe_cpu_frequency_mhz() -> u32 {
        if let Ok(content) =
            fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq")
        {
            if let Some(mhz) = parse_cpufreq_khz_to_mhz(&content) {
                return mhz;
            }
        }
        if let Ok(content) = fs::read_to_string("/proc/cpuinfo") {
            if let Some(mhz) = parse_cpu_mhz_from_cpuinfo(&content) {
                return mhz;
            }
        }
        0
    }

    fn probe_nvidia_vram_mb() -> Option<(u32, u32)> {
        let output = std::process::Command::new("nvidia-smi")
            .args([
                "--query-gpu=memory.total,memory.free",
                "--format=csv,noheader,nounits",
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let stdout = std::str::from_utf8(&output.stdout).ok()?;
        parse_nvidia_smi_vram_mb(stdout)
    }

    fn probe_drm_vram_mb() -> Option<(u32, u32)> {
        let entries = fs::read_dir("/sys/class/drm").ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if !name_str.starts_with("card") || name_str.contains('-') {
                continue;
            }
            let dev_dir = entry.path().join("device");
            let total_path = dev_dir.join("mem_info_vram_total");
            if let Ok(total_raw) = fs::read_to_string(total_path) {
                if let Some(total_mb) = parse_drm_vram_bytes_to_mb(&total_raw) {
                    if total_mb > 0 {
                        let used_mb = fs::read_to_string(dev_dir.join("mem_info_vram_used"))
                            .ok()
                            .and_then(|s| parse_drm_vram_bytes_to_mb(&s))
                            .unwrap_or(0);
                        return Some((total_mb, total_mb.saturating_sub(used_mb)));
                    }
                }
            }
        }
        None
    }

    /// Returns true if `ip` belongs to the Tailscale CGNAT (`100.64.0.0/10`) or ULA
    /// (`fd7a:115c:a1e0::/48`) ranges.
    pub fn is_tailscale_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                o[0] == 100 && (o[1] & 0xC0) == 64
            }
            IpAddr::V6(v6) => {
                let s = v6.segments();
                s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
            }
        }
    }

    fn is_routable_overlay_ip(ip: IpAddr) -> bool {
        if ip.is_loopback() || ip.is_unspecified() {
            return false;
        }
        match ip {
            IpAddr::V4(v4) => !v4.is_link_local(),
            IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
        }
    }

    /// Parses `ip -o addr show` output into overlay endpoints (`WireGuard` / `Tailscale`),
    /// preferring IPv4 over IPv6 per transport and skipping loopback, link-local, and
    /// unspecified addresses.
    pub fn parse_ip_addr_show_overlay(
        output: &str,
        port: u16,
    ) -> HashMap<crate::overlay::TransportType, String> {
        let mut found: HashMap<crate::overlay::TransportType, (bool, String)> = HashMap::new();
        if port == 0 {
            return HashMap::new();
        }
        for line in output.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 4 {
                continue;
            }
            let iface = parts[1].split('@').next().unwrap_or(parts[1]);
            let family = parts[2];
            if family != "inet" && family != "inet6" {
                continue;
            }
            let addr_token = parts[3].split('/').next().unwrap_or(parts[3]);
            let Ok(ip) = addr_token.parse::<IpAddr>() else {
                continue;
            };
            if !is_routable_overlay_ip(ip) {
                continue;
            }
            let transport = if iface.starts_with("tailscale") || is_tailscale_ip(ip) {
                crate::overlay::TransportType::Tailscale
            } else if iface.starts_with("wg") {
                crate::overlay::TransportType::WireGuard
            } else {
                continue;
            };
            let is_v4 = ip.is_ipv4();
            let ep = SocketAddr::new(ip, port).to_string();
            match found.get(&transport) {
                Some((true, _)) => {}
                Some((false, _)) if !is_v4 => {}
                _ => {
                    found.insert(transport, (is_v4, ep));
                }
            }
        }
        found.into_iter().map(|(t, (_, ep))| (t, ep)).collect()
    }

    /// Probes local overlay network interfaces (`tailscale*`, `wg*`, Tailscale IP ranges)
    /// without blocking on `tailscaled`. Returns an empty map if `ip` is unavailable or fails.
    pub fn probe_local_overlay_endpoints(
        port: u16,
    ) -> HashMap<crate::overlay::TransportType, String> {
        if port == 0 {
            return HashMap::new();
        }
        let Ok(output) = std::process::Command::new("ip")
            .args(["-o", "addr", "show"])
            .output()
        else {
            return HashMap::new();
        };
        if !output.status.success() {
            return HashMap::new();
        }
        let Ok(stdout) = std::str::from_utf8(&output.stdout) else {
            return HashMap::new();
        };
        parse_ip_addr_show_overlay(stdout, port)
    }

    /// Formats a transport endpoint string for `ActiveTransports::endpoints`.
    pub fn format_transport_endpoint(
        transport: crate::overlay::TransportType,
        endpoint: &str,
    ) -> String {
        let scheme = match transport {
            crate::overlay::TransportType::LanBroadcast => "lan",
            crate::overlay::TransportType::WireGuard => "wireguard",
            crate::overlay::TransportType::Tailscale => "tailscale",
            crate::overlay::TransportType::DirectTcp => "direct_tcp",
        };
        format!("{scheme}://{endpoint}")
    }

    /// Extracts validated overlay endpoints (`WireGuard`, `Tailscale`, `DirectTcp`) from a
    /// peer's announced [`ActiveTransports`]. Rejects unparseable addresses, port `0`, and
    /// unspecified (`0.0.0.0` / `::`) addresses.
    pub fn extract_overlay_endpoints(
        transports: &ActiveTransports,
    ) -> HashMap<crate::overlay::TransportType, String> {
        let mut out = HashMap::new();
        for raw in &transports.endpoints {
            let entry = raw.trim();
            let (transport, addr_str) = if let Some(rest) = entry.strip_prefix("wireguard://") {
                (crate::overlay::TransportType::WireGuard, rest)
            } else if let Some(rest) = entry.strip_prefix("tailscale://") {
                (crate::overlay::TransportType::Tailscale, rest)
            } else if let Some(rest) = entry.strip_prefix("direct_tcp://") {
                (crate::overlay::TransportType::DirectTcp, rest)
            } else if entry.starts_with("lan://") {
                continue;
            } else {
                let Ok(addr) = entry.parse::<SocketAddr>() else {
                    continue;
                };
                if addr.port() == 0 || addr.ip().is_unspecified() {
                    continue;
                }
                if is_tailscale_ip(addr.ip()) {
                    out.insert(crate::overlay::TransportType::Tailscale, addr.to_string());
                } else if transports.wireguard && !transports.tailscale && !addr.ip().is_loopback()
                {
                    out.insert(crate::overlay::TransportType::WireGuard, addr.to_string());
                }
                continue;
            };
            let Ok(addr) = addr_str.parse::<SocketAddr>() else {
                continue;
            };
            if addr.port() == 0 || addr.ip().is_unspecified() {
                continue;
            }
            out.insert(transport, addr.to_string());
        }
        out
    }

    fn apply_overlay_endpoints(
        caps: &mut NodeCapabilities,
        overlay: HashMap<crate::overlay::TransportType, String>,
    ) {
        let mut ordered: Vec<(crate::overlay::TransportType, String)> =
            overlay.into_iter().collect();
        ordered.sort_by_key(|(t, _)| *t);
        for (transport, ep) in ordered {
            match transport {
                crate::overlay::TransportType::WireGuard => caps.transports.wireguard = true,
                crate::overlay::TransportType::Tailscale => caps.transports.tailscale = true,
                crate::overlay::TransportType::DirectTcp => caps.transports.direct_tcp = true,
                crate::overlay::TransportType::LanBroadcast => continue,
            }
            let tagged = format_transport_endpoint(transport, &ep);
            if !caps.transports.endpoints.contains(&tagged) {
                caps.transports.endpoints.push(tagged);
            }
        }
    }

    fn probe_base_node_capabilities() -> NodeCapabilities {
        let mut caps = NodeCapabilities::default();

        // 1. Probe CPU frequency & RAM via /sys and /proc if on Linux
        caps.hardware.cpu_frequency_mhz = probe_cpu_frequency_mhz();

        if Path::new("/proc/meminfo").exists() {
            if let Ok(content) = fs::read_to_string("/proc/meminfo") {
                for line in content.lines() {
                    if line.starts_with("MemTotal:") {
                        if let Some(kb_str) = line.split_whitespace().nth(1) {
                            if let Ok(val) = kb_str.parse::<u64>() {
                                caps.hardware.ram_total_kb = val;
                            }
                        }
                    } else if line.starts_with("MemAvailable:") {
                        if let Some(kb_str) = line.split_whitespace().nth(1) {
                            if let Ok(val) = kb_str.parse::<u64>() {
                                caps.hardware.ram_available_kb = val;
                            }
                        }
                    }
                }
            }
        }

        // 2. Probe GPIO & I2C
        caps.has_gpio =
            Path::new("/dev/gpiochip0").exists() || Path::new("/sys/class/gpio").exists();
        caps.has_i2c = Path::new("/dev/i2c-0").exists() || Path::new("/dev/i2c-1").exists();

        // 3. Probe GPU (never fabricate VRAM sizes when real telemetry is unavailable)
        if Path::new("/dev/nvidia0").exists() {
            caps.vram.gpu_vendor = "NVIDIA".to_string();
            caps.vram.gpu_model = Some("NVIDIA GPU Accelerator".to_string());
            if let Some((total_mb, avail_mb)) = probe_nvidia_vram_mb() {
                caps.vram.vram_total_mb = total_mb;
                caps.vram.vram_available_mb = avail_mb;
            }
            caps.engines.llm_inference = true;
        } else if Path::new("/sys/class/drm").exists() {
            caps.vram.gpu_vendor = "Generic DRM".to_string();
            if let Some((total_mb, avail_mb)) = probe_drm_vram_mb() {
                caps.vram.vram_total_mb = total_mb;
                caps.vram.vram_available_mb = avail_mb;
            }
        }

        caps
    }

    /// Probes the local operating environment for hardware, VRAM, peripheral interfaces, and
    /// overlay transport endpoints (using `MIOS_PORTS_NODE` when set).
    /// Parity twin: usr/libexec/mios/node/capabilities.py (probe_node_capabilities)
    pub fn probe_node_capabilities() -> NodeCapabilities {
        let mut caps = probe_base_node_capabilities();
        if let Some(port) = crate::ssot::get("MIOS_PORTS_NODE").and_then(|p| p.parse::<u16>().ok())
        {
            if port > 0 {
                let overlay = probe_local_overlay_endpoints(port);
                apply_overlay_endpoints(&mut caps, overlay);
            }
        }
        caps
    }

    /// Probes local node capabilities with explicit overlay transport configuration.
    pub fn probe_node_capabilities_with_transports(
        port: u16,
        probe_local_overlay: bool,
        extra_overlay: &HashMap<crate::overlay::TransportType, SocketAddr>,
    ) -> NodeCapabilities {
        let mut caps = probe_base_node_capabilities();
        let mut overlay = if probe_local_overlay {
            probe_local_overlay_endpoints(port)
        } else {
            HashMap::new()
        };
        for (&transport, &addr) in extra_overlay {
            if addr.port() > 0 && !addr.ip().is_unspecified() {
                overlay.insert(transport, addr.to_string());
            }
        }
        apply_overlay_endpoints(&mut caps, overlay);
        caps
    }

    /// In-memory cluster capability registry for tracking mesh peers and candidate scheduling.
    #[derive(Debug, Default)]
    pub struct CapabilityRegistry {
        peers: Arc<Mutex<HashMap<u32, (NodeAnnouncePayload, u64)>>>,
    }

    impl CapabilityRegistry {
        pub fn new() -> Self {
            Self {
                peers: Arc::new(Mutex::new(HashMap::new())),
            }
        }

        pub fn register_announce(&self, payload: NodeAnnouncePayload, received_at_utc: u64) {
            let mut map = self.peers.lock().unwrap();
            map.insert(payload.node_id, (payload, received_at_utc));
        }

        pub fn get_capabilities(&self, node_id: u32) -> Option<NodeCapabilities> {
            let map = self.peers.lock().unwrap();
            map.get(&node_id).map(|(p, _)| p.capabilities.clone())
        }

        /// Parity twin: usr/libexec/mios/node/capabilities.py (CapabilityRegistry.get_announce)
        pub fn get_announce(&self, node_id: u32) -> Option<NodeAnnouncePayload> {
            let map = self.peers.lock().unwrap();
            map.get(&node_id).map(|(p, _)| p.clone())
        }

        /// Finds all registered node IDs matching specific hardware and execution requirements.
        pub fn find_eligible_nodes(
            &self,
            min_ram_kb: u64,
            min_vram_mb: u32,
            require_wasm: bool,
            require_native: bool,
            require_gpio: bool,
            require_i2c: bool,
        ) -> Vec<u32> {
            let map = self.peers.lock().unwrap();
            let mut candidates = Vec::new();

            for (&node_id, (payload, _)) in map.iter() {
                let caps = &payload.capabilities;
                if caps.hardware.ram_available_kb < min_ram_kb {
                    continue;
                }
                if caps.vram.vram_available_mb < min_vram_mb {
                    continue;
                }
                if require_wasm && !caps.engines.wasm_tier {
                    continue;
                }
                if require_native && !caps.engines.native_tier {
                    continue;
                }
                if require_gpio && !caps.has_gpio {
                    continue;
                }
                if require_i2c && !caps.has_i2c {
                    continue;
                }
                candidates.push(node_id);
            }

            candidates.sort();
            candidates
        }

        /// Evicts announces older than max_age_secs.
        pub fn evict_stale(&self, max_age_secs: u64, now_utc: u64) -> usize {
            let mut map = self.peers.lock().unwrap();
            let before_len = map.len();
            map.retain(|_, (_, last_seen)| now_utc.saturating_sub(*last_seen) <= max_age_secs);
            before_len - map.len()
        }

        pub fn active_node_count(&self) -> usize {
            self.peers.lock().unwrap().len()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_node_announce_frame_roundtrip() {
            let mut caps = NodeCapabilities::default();
            caps.hardware.ram_total_kb = 16 * 1024 * 1024;
            caps.vram.vram_total_mb = 12288;
            caps.vram.gpu_vendor = "NVIDIA".to_string();
            caps.has_gpio = true;

            let payload = NodeAnnouncePayload::new(42, "edge-blade-01".to_string(), caps);
            let frame = payload.to_frame().unwrap();

            assert_eq!(frame.header.msg_type, MessageType::NodeAnnounce);
            assert_eq!(frame.header.node_id, 42);

            let received = Frame::decode(&frame.encode().unwrap()).unwrap();
            let decoded = NodeAnnouncePayload::from_frame(&received).unwrap();
            assert_eq!(decoded.node_id, 42);
            assert_eq!(decoded.hostname, "edge-blade-01");
            assert_eq!(decoded.capabilities.vram.gpu_vendor, "NVIDIA");
            assert_eq!(decoded.capabilities.vram.vram_total_mb, 12288);
            assert!(decoded.capabilities.has_gpio);
        }

        #[test]
        fn test_capability_registry_filtering_and_eviction() {
            let registry = CapabilityRegistry::new();

            let mut caps1 = NodeCapabilities::default();
            caps1.hardware.ram_available_kb = 2 * 1024 * 1024;
            caps1.vram.vram_available_mb = 0;
            caps1.has_gpio = true;

            let mut caps2 = NodeCapabilities::default();
            caps2.hardware.ram_available_kb = 8 * 1024 * 1024;
            caps2.vram.vram_available_mb = 4096;
            caps2.has_gpio = false;

            let node1 = NodeAnnouncePayload::new(101, "worker-iot".to_string(), caps1);
            let node2 = NodeAnnouncePayload::new(102, "worker-gpu".to_string(), caps2);

            registry.register_announce(node1, 1000);
            registry.register_announce(node2, 1000);

            // Find nodes with GPU VRAM >= 2048MB
            let gpu_nodes = registry.find_eligible_nodes(1024, 2048, false, false, false, false);
            assert_eq!(gpu_nodes, vec![102]);

            // Find nodes with GPIO support
            let gpio_nodes = registry.find_eligible_nodes(1024, 0, false, false, true, false);
            assert_eq!(gpio_nodes, vec![101]);

            // Find nodes with RAM >= 3GB
            let ram_nodes =
                registry.find_eligible_nodes(3 * 1024 * 1024, 0, false, false, false, false);
            assert_eq!(ram_nodes, vec![102]);

            // Test stale eviction at t=1050 with max_age=30s
            let evicted = registry.evict_stale(30, 1050);
            assert_eq!(evicted, 2);
            assert_eq!(registry.active_node_count(), 0);
        }

        #[test]
        fn test_cpu_frequency_parsers() {
            let cpuinfo = "processor\t: 0\ncpu MHz\t\t: 3499.912\n";
            assert_eq!(parse_cpu_mhz_from_cpuinfo(cpuinfo), Some(3500));
            assert_eq!(parse_cpu_mhz_from_cpuinfo("processor\t: 0\n"), None);
            assert_eq!(parse_cpu_mhz_from_cpuinfo("cpu MHz\t: 0\n"), None);

            assert_eq!(parse_cpufreq_khz_to_mhz("4200000\n"), Some(4200));
            assert_eq!(parse_cpufreq_khz_to_mhz("0\n"), None);
            assert_eq!(parse_cpufreq_khz_to_mhz("invalid"), None);
        }

        #[test]
        fn test_gpu_vram_parsers() {
            assert_eq!(
                parse_nvidia_smi_vram_mb("12288, 10112\n8192, 4096\n"),
                Some((12288, 10112))
            );
            // Free cannot exceed total
            assert_eq!(parse_nvidia_smi_vram_mb("8192, 9999\n"), Some((8192, 8192)));
            assert_eq!(parse_nvidia_smi_vram_mb(""), None);
            assert_eq!(parse_nvidia_smi_vram_mb("N/A, N/A\n"), None);

            let sixteen_gib = format!("{}\n", 16u64 * 1024 * 1024 * 1024);
            assert_eq!(parse_drm_vram_bytes_to_mb(&sixteen_gib), Some(16384));
            assert_eq!(parse_drm_vram_bytes_to_mb("bad"), None);
        }

        #[test]
        fn test_parse_ip_addr_show_overlay() {
            use crate::overlay::TransportType;
            let sample = "\
1: lo    inet 127.0.0.1/8 scope host lo\n\
2: eth0    inet 192.168.1.20/24 brd 192.168.1.255 scope global eth0\n\
3: tailscale0    inet6 fd7a:115c:a1e0::1/128 scope global\n\
3: tailscale0    inet6 fe80::1234/64 scope link\n\
3: tailscale0    inet 100.64.0.42/32 scope global tailscale0\n\
4: wg0    inet 10.77.0.5/24 scope global wg0\n\
4: wg0    inet 0.0.0.0/32 scope global wg0\n";
            let parsed = parse_ip_addr_show_overlay(sample, 8650);
            assert_eq!(
                parsed.get(&TransportType::Tailscale).map(String::as_str),
                Some("100.64.0.42:8650")
            );
            assert_eq!(
                parsed.get(&TransportType::WireGuard).map(String::as_str),
                Some("10.77.0.5:8650")
            );
            assert_eq!(parsed.len(), 2);
            assert!(parse_ip_addr_show_overlay(sample, 0).is_empty());

            // IPv6-only Tailscale ULA is accepted when no IPv4 is present.
            let v6_only = "3: tailscale0    inet6 fd7a:115c:a1e0::9/128 scope global\n";
            let parsed_v6 = parse_ip_addr_show_overlay(v6_only, 8650);
            assert_eq!(
                parsed_v6.get(&TransportType::Tailscale).map(String::as_str),
                Some("[fd7a:115c:a1e0::9]:8650")
            );
        }

        #[test]
        fn test_extract_overlay_endpoints() {
            use crate::overlay::TransportType;
            let transports = ActiveTransports {
                lan_broadcast: true,
                direct_tcp: true,
                tailscale: true,
                wireguard: true,
                ble_mesh: false,
                endpoints: vec![
                    "lan://192.168.1.50:8650".to_string(),
                    "tailscale://127.0.0.1:41001".to_string(),
                    "wireguard://10.77.0.8:8650".to_string(),
                    "direct_tcp://0.0.0.0:8650".to_string(),
                    "tailscale://100.64.0.99:0".to_string(),
                    "tailscale://not-an-addr".to_string(),
                ],
            };
            let extracted = extract_overlay_endpoints(&transports);
            assert_eq!(
                extracted.get(&TransportType::Tailscale).map(String::as_str),
                Some("127.0.0.1:41001")
            );
            assert_eq!(
                extracted.get(&TransportType::WireGuard).map(String::as_str),
                Some("10.77.0.8:8650")
            );
            assert!(!extracted.contains_key(&TransportType::DirectTcp));
            assert_eq!(extracted.len(), 2);

            // Bare Tailscale IP without scheme is accepted as Tailscale.
            let bare_ts = ActiveTransports {
                endpoints: vec!["100.64.0.12:8650".to_string(), "127.0.0.1:8650".to_string()],
                ..Default::default()
            };
            let bare_extracted = extract_overlay_endpoints(&bare_ts);
            assert_eq!(
                bare_extracted
                    .get(&TransportType::Tailscale)
                    .map(String::as_str),
                Some("100.64.0.12:8650")
            );
            assert_eq!(bare_extracted.len(), 1);
        }
    }
}

pub mod hardware {
    //! MiOS Edge Node Hardware Abstraction Layer (HAL) & Wasm Sandbox Host Imports
    //! Enforces strict allowlist permissions for GPIO and I2C interactions from sandboxed Wasm guests.

    use serde::{Deserialize, Serialize};
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex, RwLock};

    #[repr(i32)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum HardwareErrorCode {
        Success = 0,
        PermissionDenied = -1,
        DeviceNotFound = -2,
        InvalidParameter = -3,
        IoError = -4,
        ReadOnlyPin = -5,
    }

    impl std::fmt::Display for HardwareErrorCode {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{:?} ({})", self, *self as i32)
        }
    }

    impl std::error::Error for HardwareErrorCode {}

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub struct HardwareAllowlist {
        pub allowed_gpio_pins: HashSet<u32>,
        pub read_only_gpio_pins: HashSet<u32>,
        pub allowed_i2c_buses: HashSet<u8>,
        pub allowed_i2c_addresses: HashSet<u16>,
        pub max_i2c_transfer_len: usize,
    }

    impl Default for HardwareAllowlist {
        fn default() -> Self {
            Self {
                allowed_gpio_pins: [4, 17, 27, 22].into_iter().collect(),
                read_only_gpio_pins: [4].into_iter().collect(),
                allowed_i2c_buses: [1].into_iter().collect(),
                allowed_i2c_addresses: [0x48, 0x68, 0x76, 0x77].into_iter().collect(),
                max_i2c_transfer_len: 256,
            }
        }
    }

    pub trait HardwareDriver: Send + Sync {
        fn gpio_read(&self, pin: u32) -> Result<u8, HardwareErrorCode>;
        fn gpio_write(&self, pin: u32, value: u8) -> Result<(), HardwareErrorCode>;
        fn i2c_transfer(
            &self,
            bus: u8,
            addr: u16,
            write_buf: &[u8],
            read_buf: &mut [u8],
        ) -> Result<usize, HardwareErrorCode>;
    }

    /// Thread-safe in-memory Mock Hardware Driver for testing, emulation, and containerized runtimes
    #[derive(Debug, Default)]
    pub struct MockHardwareDriver {
        gpio_pins: Mutex<HashMap<u32, u8>>,
        i2c_registers: Mutex<HashMap<(u8, u16, u8), u8>>,
    }

    impl MockHardwareDriver {
        pub fn new() -> Self {
            Self {
                gpio_pins: Mutex::new(HashMap::new()),
                i2c_registers: Mutex::new(HashMap::new()),
            }
        }

        pub fn set_mock_gpio(&self, pin: u32, val: u8) {
            let mut pins = self.gpio_pins.lock().unwrap();
            pins.insert(pin, val);
        }

        pub fn get_mock_gpio(&self, pin: u32) -> Option<u8> {
            let pins = self.gpio_pins.lock().unwrap();
            pins.get(&pin).copied()
        }

        pub fn set_mock_i2c_register(&self, bus: u8, addr: u16, reg: u8, val: u8) {
            let mut regs = self.i2c_registers.lock().unwrap();
            regs.insert((bus, addr, reg), val);
        }

        /// Parity twin: usr/libexec/mios/node/hardware.py (MockHardwareDriver.get_mock_i2c_register)
        pub fn get_mock_i2c_register(&self, bus: u8, addr: u16, reg: u8) -> Option<u8> {
            let regs = self.i2c_registers.lock().unwrap();
            regs.get(&(bus, addr, reg)).copied()
        }
    }

    impl HardwareDriver for MockHardwareDriver {
        fn gpio_read(&self, pin: u32) -> Result<u8, HardwareErrorCode> {
            let pins = self.gpio_pins.lock().unwrap();
            Ok(*pins.get(&pin).unwrap_or(&0))
        }

        fn gpio_write(&self, pin: u32, value: u8) -> Result<(), HardwareErrorCode> {
            let mut pins = self.gpio_pins.lock().unwrap();
            pins.insert(pin, value);
            Ok(())
        }

        fn i2c_transfer(
            &self,
            bus: u8,
            addr: u16,
            write_buf: &[u8],
            read_buf: &mut [u8],
        ) -> Result<usize, HardwareErrorCode> {
            let mut regs = self.i2c_registers.lock().unwrap();

            // If writing to a register address (write_buf[0] = reg, write_buf[1..] = values)
            if !write_buf.is_empty() {
                let mut reg = write_buf[0];
                for &val in &write_buf[1..] {
                    regs.insert((bus, addr, reg), val);
                    reg = reg.wrapping_add(1);
                }
            }

            // If reading: if write_buf has 1 byte (register pointer), read starting at that register
            if !read_buf.is_empty() {
                let start_reg = if !write_buf.is_empty() {
                    write_buf[0]
                } else {
                    0
                };
                for (idx, slot) in read_buf.iter_mut().enumerate() {
                    let current_reg = start_reg.wrapping_add(idx as u8);
                    *slot = *regs.get(&(bus, addr, current_reg)).unwrap_or(&0);
                }
            }

            Ok(read_buf.len())
        }
    }

    /// Linux Sysfs / I2C-dev hardware driver interacting with actual kernel hardware paths
    #[derive(Debug, Default)]
    pub struct LinuxSysfsHardwareDriver {
        sysfs_gpio_root: String,
        dev_i2c_root: String,
    }

    impl LinuxSysfsHardwareDriver {
        pub fn new() -> Self {
            Self {
                sysfs_gpio_root: "/sys/class/gpio".to_string(),
                dev_i2c_root: "/dev".to_string(),
            }
        }

        /// Parity twin: usr/libexec/mios/node/hardware.py (LinuxSysfsHardwareDriver roots)
        pub fn with_custom_roots(sysfs_gpio_root: &str, dev_i2c_root: &str) -> Self {
            Self {
                sysfs_gpio_root: sysfs_gpio_root.to_string(),
                dev_i2c_root: dev_i2c_root.to_string(),
            }
        }
    }

    impl HardwareDriver for LinuxSysfsHardwareDriver {
        fn gpio_read(&self, pin: u32) -> Result<u8, HardwareErrorCode> {
            let val_path = format!("{}/gpio{}/value", self.sysfs_gpio_root, pin);
            if !Path::new(&val_path).exists() {
                return Err(HardwareErrorCode::DeviceNotFound);
            }
            match fs::read_to_string(&val_path) {
                Ok(content) => {
                    let trimmed = content.trim();
                    if trimmed == "1" {
                        Ok(1)
                    } else {
                        Ok(0)
                    }
                }
                Err(_) => Err(HardwareErrorCode::IoError),
            }
        }

        fn gpio_write(&self, pin: u32, value: u8) -> Result<(), HardwareErrorCode> {
            let val_path = format!("{}/gpio{}/value", self.sysfs_gpio_root, pin);
            if !Path::new(&val_path).exists() {
                return Err(HardwareErrorCode::DeviceNotFound);
            }
            let content = if value != 0 { "1" } else { "0" };
            match fs::write(&val_path, content) {
                Ok(_) => Ok(()),
                Err(_) => Err(HardwareErrorCode::IoError),
            }
        }

        fn i2c_transfer(
            &self,
            bus: u8,
            _addr: u16,
            _write_buf: &[u8],
            _read_buf: &mut [u8],
        ) -> Result<usize, HardwareErrorCode> {
            let dev_path = format!("{}/i2c-{}", self.dev_i2c_root, bus);
            if !Path::new(&dev_path).exists() {
                return Err(HardwareErrorCode::DeviceNotFound);
            }
            // In containerized or driver-free hosts without root i2c capabilities:
            Err(HardwareErrorCode::IoError)
        }
    }

    /// Sandboxed Hardware Controller with strict Allowlist enforcement for Wasm Host Imports
    pub struct SandboxedHardwareController {
        allowlist: RwLock<HardwareAllowlist>,
        driver: Arc<dyn HardwareDriver>,
    }

    impl SandboxedHardwareController {
        pub fn new(allowlist: HardwareAllowlist, driver: Arc<dyn HardwareDriver>) -> Self {
            Self {
                allowlist: RwLock::new(allowlist),
                driver,
            }
        }

        pub fn new_mock(allowlist: HardwareAllowlist) -> (Self, Arc<MockHardwareDriver>) {
            let mock_driver = Arc::new(MockHardwareDriver::new());
            let controller = Self::new(allowlist, mock_driver.clone());
            (controller, mock_driver)
        }

        pub fn update_allowlist(&self, allowlist: HardwareAllowlist) {
            let mut w = self.allowlist.write().unwrap();
            *w = allowlist;
        }

        pub fn get_allowlist(&self) -> HardwareAllowlist {
            self.allowlist.read().unwrap().clone()
        }

        // --- Host Import Interfaces ---

        /// Host import `mios_sys_gpio_read(pin: u32) -> Result<u8, HardwareErrorCode>`
        pub fn mios_sys_gpio_read(&self, pin: u32) -> Result<u8, HardwareErrorCode> {
            let allowlist = self.allowlist.read().unwrap();
            if !allowlist.allowed_gpio_pins.contains(&pin) {
                return Err(HardwareErrorCode::PermissionDenied);
            }
            self.driver.gpio_read(pin)
        }

        /// Host import `mios_sys_gpio_write(pin: u32, value: u8) -> Result<(), HardwareErrorCode>`
        pub fn mios_sys_gpio_write(&self, pin: u32, value: u8) -> Result<(), HardwareErrorCode> {
            let allowlist = self.allowlist.read().unwrap();
            if !allowlist.allowed_gpio_pins.contains(&pin) {
                return Err(HardwareErrorCode::PermissionDenied);
            }
            if allowlist.read_only_gpio_pins.contains(&pin) {
                return Err(HardwareErrorCode::ReadOnlyPin);
            }
            self.driver.gpio_write(pin, value)
        }

        /// Host import `mios_sys_i2c_transfer`
        pub fn mios_sys_i2c_transfer(
            &self,
            bus: u8,
            addr: u16,
            write_buf: &[u8],
            read_buf: &mut [u8],
        ) -> Result<usize, HardwareErrorCode> {
            let allowlist = self.allowlist.read().unwrap();
            if !allowlist.allowed_i2c_buses.contains(&bus) {
                return Err(HardwareErrorCode::PermissionDenied);
            }
            if !allowlist.allowed_i2c_addresses.contains(&addr) {
                return Err(HardwareErrorCode::PermissionDenied);
            }
            if write_buf.len() > allowlist.max_i2c_transfer_len
                || read_buf.len() > allowlist.max_i2c_transfer_len
            {
                return Err(HardwareErrorCode::InvalidParameter);
            }
            self.driver.i2c_transfer(bus, addr, write_buf, read_buf)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_allowlist_gpio_access() {
            let mut allowlist = HardwareAllowlist::default();
            allowlist.allowed_gpio_pins.insert(17);
            allowlist.read_only_gpio_pins.insert(4);

            let (controller, mock) = SandboxedHardwareController::new_mock(allowlist);

            // Allowed write to pin 17
            assert_eq!(controller.mios_sys_gpio_write(17, 1), Ok(()));
            assert_eq!(mock.get_mock_gpio(17), Some(1));
            assert_eq!(controller.mios_sys_gpio_read(17), Ok(1));

            // Read-only pin 4 cannot be written
            assert_eq!(
                controller.mios_sys_gpio_write(4, 1),
                Err(HardwareErrorCode::ReadOnlyPin)
            );
            // But read is allowed
            assert_eq!(controller.mios_sys_gpio_read(4), Ok(0));

            // Unallowed pin 99
            assert_eq!(
                controller.mios_sys_gpio_read(99),
                Err(HardwareErrorCode::PermissionDenied)
            );
            assert_eq!(
                controller.mios_sys_gpio_write(99, 1),
                Err(HardwareErrorCode::PermissionDenied)
            );
        }

        #[test]
        fn test_allowlist_i2c_transfer() {
            let allowlist = HardwareAllowlist::default(); // allowed bus 1, addr 0x48, 0x68, 0x76, 0x77
            let (controller, mock) = SandboxedHardwareController::new_mock(allowlist);

            // Set up mock register on bus 1, addr 0x68, reg 0x10 = 0xAB
            mock.set_mock_i2c_register(1, 0x68, 0x10, 0xAB);

            // Valid transfer on allowed bus 1, addr 0x68
            let write_data = [0x10u8];
            let mut read_data = [0u8; 1];
            let res = controller.mios_sys_i2c_transfer(1, 0x68, &write_data, &mut read_data);
            assert_eq!(res, Ok(1));
            assert_eq!(read_data[0], 0xAB);

            // Disallowed address 0x55
            let res_disallowed_addr =
                controller.mios_sys_i2c_transfer(1, 0x55, &write_data, &mut read_data);
            assert_eq!(
                res_disallowed_addr,
                Err(HardwareErrorCode::PermissionDenied)
            );

            // Disallowed bus 2
            let res_disallowed_bus =
                controller.mios_sys_i2c_transfer(2, 0x68, &write_data, &mut read_data);
            assert_eq!(res_disallowed_bus, Err(HardwareErrorCode::PermissionDenied));
        }
    }
}

pub mod watchdog {
    //! MiOS Hardware Watchdog Supervisor & Device Controller
    //! Integrates Linux `/dev/watchdog` timer with automatic keepalive pinging, systemd notify fallback,
    //! and safe magic close ('V' / 0x56) on clean termination.

    use serde::{Deserialize, Serialize};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub struct WatchdogConfig {
        pub enabled: bool,
        pub device_path: String,
        pub timeout_secs: u32,
        pub ping_interval_secs: u64,
        pub use_systemd_notify: bool,
    }

    impl Default for WatchdogConfig {
        fn default() -> Self {
            Self {
                enabled: true,
                device_path: "/dev/watchdog".to_string(),
                timeout_secs: 30,
                ping_interval_secs: 5,
                use_systemd_notify: true,
            }
        }
    }

    pub trait WatchdogDriver: Send + Sync {
        fn arm(&mut self) -> Result<(), String>;
        fn ping(&mut self) -> Result<(), String>;
        /// Sets watchdog timeout in seconds.
        fn set_timeout(&mut self, timeout_secs: u32) -> Result<u32, String>;
        /// Gets watchdog timeout in seconds.
        fn get_timeout(&self) -> Result<u32, String>;
        fn disarm_and_close(&mut self) -> Result<(), String>;
        fn is_hardware_present(&self) -> bool;
        fn is_armed(&self) -> bool;
    }

    /// Linux `/dev/watchdog` hardware driver with magic close `'V'`
    pub struct LinuxHardwareWatchdog {
        device_path: String,
        timeout_secs: u32,
        file_handle: Option<File>,
        is_present: bool,
    }

    impl LinuxHardwareWatchdog {
        pub fn new(device_path: impl Into<String>, timeout_secs: u32) -> Self {
            let path = device_path.into();
            let is_present = Path::new(&path).exists();
            Self {
                device_path: path,
                timeout_secs,
                file_handle: None,
                is_present,
            }
        }
    }

    impl WatchdogDriver for LinuxHardwareWatchdog {
        fn arm(&mut self) -> Result<(), String> {
            if !self.is_present {
                return Err(format!("Watchdog device {} not found", self.device_path));
            }

            if self.file_handle.is_none() {
                let file = OpenOptions::new()
                    .write(true)
                    .open(&self.device_path)
                    .map_err(|e| format!("Failed to open watchdog {}: {}", self.device_path, e))?;
                self.file_handle = Some(file);
            }
            Ok(())
        }

        fn ping(&mut self) -> Result<(), String> {
            if let Some(ref mut f) = self.file_handle {
                f.write_all(b"\0")
                    .map_err(|e| format!("Watchdog ping write failed: {}", e))?;
                f.flush()
                    .map_err(|e| format!("Watchdog flush failed: {}", e))?;
                Ok(())
            } else {
                Err("Watchdog is not armed / device not open".to_string())
            }
        }

        fn set_timeout(&mut self, timeout_secs: u32) -> Result<u32, String> {
            self.timeout_secs = timeout_secs;
            Ok(self.timeout_secs)
        }

        fn get_timeout(&self) -> Result<u32, String> {
            Ok(self.timeout_secs)
        }

        fn disarm_and_close(&mut self) -> Result<(), String> {
            if let Some(mut f) = self.file_handle.take() {
                // Strict Invariant: Write 'V' (0x56) magic character to disarm hardware timer cleanly
                let _ = f.write_all(b"V");
                let _ = f.flush();
            }
            Ok(())
        }

        fn is_hardware_present(&self) -> bool {
            self.is_present
        }

        fn is_armed(&self) -> bool {
            self.file_handle.is_some()
        }
    }

    /// In-memory Mock Watchdog Driver for testing and headless execution
    #[derive(Debug)]
    pub struct MockWatchdogDriver {
        pub armed: bool,
        pub ping_count: u64,
        pub last_ping: Option<Instant>,
        pub timeout_secs: u32,
        pub disarmed_safely: bool,
        pub simulated_present: bool,
    }

    impl Default for MockWatchdogDriver {
        fn default() -> Self {
            Self::new(true, 30)
        }
    }

    impl MockWatchdogDriver {
        pub fn new(simulated_present: bool, timeout_secs: u32) -> Self {
            Self {
                armed: false,
                ping_count: 0,
                last_ping: None,
                timeout_secs,
                disarmed_safely: false,
                simulated_present,
            }
        }
    }

    impl WatchdogDriver for MockWatchdogDriver {
        fn arm(&mut self) -> Result<(), String> {
            if !self.simulated_present {
                return Err("Mock hardware watchdog not present".to_string());
            }
            self.armed = true;
            self.disarmed_safely = false;
            self.last_ping = Some(Instant::now());
            Ok(())
        }

        fn ping(&mut self) -> Result<(), String> {
            if !self.armed {
                return Err("Cannot ping disarmed watchdog".to_string());
            }
            self.ping_count += 1;
            self.last_ping = Some(Instant::now());
            Ok(())
        }

        fn set_timeout(&mut self, timeout_secs: u32) -> Result<u32, String> {
            self.timeout_secs = timeout_secs;
            Ok(self.timeout_secs)
        }

        fn get_timeout(&self) -> Result<u32, String> {
            Ok(self.timeout_secs)
        }

        fn disarm_and_close(&mut self) -> Result<(), String> {
            if self.armed {
                self.armed = false;
                self.disarmed_safely = true;
            }
            Ok(())
        }

        fn is_hardware_present(&self) -> bool {
            self.simulated_present
        }

        fn is_armed(&self) -> bool {
            self.armed
        }
    }

    /// Watchdog Supervisor managing keepalive loop and clean shutdown
    pub struct WatchdogSupervisor {
        pub config: WatchdogConfig,
        driver: Arc<Mutex<dyn WatchdogDriver>>,
    }

    impl WatchdogSupervisor {
        pub fn new(config: WatchdogConfig, driver: Arc<Mutex<dyn WatchdogDriver>>) -> Self {
            Self { config, driver }
        }

        pub fn new_mock(config: WatchdogConfig) -> (Self, Arc<Mutex<MockWatchdogDriver>>) {
            let mock = Arc::new(Mutex::new(MockWatchdogDriver::new(
                true,
                config.timeout_secs,
            )));
            let supervisor = Self {
                config,
                driver: mock.clone(),
            };
            (supervisor, mock)
        }

        pub fn arm(&self) -> Result<(), String> {
            let mut d = self.driver.lock().unwrap();
            d.arm()
        }

        pub fn ping(&self) -> Result<(), String> {
            let mut d = self.driver.lock().unwrap();
            d.ping()
        }

        pub fn disarm(&self) -> Result<(), String> {
            let mut d = self.driver.lock().unwrap();
            d.disarm_and_close()
        }

        pub fn is_armed(&self) -> bool {
            let d = self.driver.lock().unwrap();
            d.is_armed()
        }

        pub fn is_present(&self) -> bool {
            let d = self.driver.lock().unwrap();
            d.is_hardware_present()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_mock_watchdog_lifecycle() {
            let config = WatchdogConfig::default();
            let (supervisor, mock) = WatchdogSupervisor::new_mock(config);

            assert!(supervisor.is_present());
            assert!(!supervisor.is_armed());

            // Arm
            supervisor.arm().unwrap();
            assert!(supervisor.is_armed());

            // Ping 3 times
            supervisor.ping().unwrap();
            supervisor.ping().unwrap();
            supervisor.ping().unwrap();

            {
                let m = mock.lock().unwrap();
                assert_eq!(m.ping_count, 3);
                assert!(!m.disarmed_safely);
            }

            // Disarm safely with 'V'
            supervisor.disarm().unwrap();
            assert!(!supervisor.is_armed());

            {
                let m = mock.lock().unwrap();
                assert!(m.disarmed_safely);
            }

            // Ping after disarm fails
            assert!(supervisor.ping().is_err());
        }

        #[test]
        fn test_linux_watchdog_absent_graceful_detection() {
            let mut driver = LinuxHardwareWatchdog::new("/tmp/nonexistent_watchdog_device", 30);
            assert!(!driver.is_hardware_present());
            assert!(!driver.is_armed());

            let arm_res = driver.arm();
            assert!(arm_res.is_err());
        }
    }
}
