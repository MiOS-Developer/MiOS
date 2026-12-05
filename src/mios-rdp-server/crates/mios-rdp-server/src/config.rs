//! native.json, written by `mios-rdp native` from the SSOT ([remote.rdp], [remote.rdp.native],
//! [remote.rdp.redirect], [remote.rdp.naming]) plus runtime facts. Every default here equals the
//! SSOT value (rdp-native-design.md 9); a missing key never changes behaviour.
#![forbid(unsafe_code)]

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

fn d_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Native {
    pub codec: String,
    pub encoder: String,
    pub openh264_library: String,
    pub encoder_threads: u16,
    pub encoder_complexity: String,
    pub initial_bitrate_kbps: u32,
    pub min_bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub qp_min: i32,
    pub qp_max: i32,
    pub refine_static: bool,
    pub frames_in_flight: u32,
    pub cursor: String,
    pub color_matrix: String,
    pub capture_modifiers: String,
    pub capture_path: String,
    pub convert_threads: usize,
    pub gpu_priority: String,
    pub gpu_guard: bool,
    pub gpu_guard_min_hz: u32,
    pub auto_reconnect: bool,
    pub auto_reconnect_seconds: u64,
    pub auth_backoff_seconds: u64,
    pub keepalive_seconds: u64,
    pub tcp_send_buffer_kib: u32,
    pub tcp_notsent_lowat_kib: u32,
    pub udp_transport: bool,
    pub log_negotiation: bool,
    pub bitmap_hz: u32,
    pub progressive: bool,
    pub progressive_hz: u32,
    pub progressive_quant: u8,
    pub audio_control_program: String,
    pub audio_server: String,
    pub audio_recovery_attempts: u32,
    pub audio_recovery_interval_ms: u64,
    pub microphone_queue_packets: usize,
    /// How often the session microphone source is checked for applications reading it.
    pub microphone_poll_ms: u64,
    /// The client microphone stays open this long after the last application stopped reading.
    pub microphone_idle_stop_ms: u64,
    pub speaker_packet_ms: u32,
    pub speaker_max_latency_ms: u32,
    pub speaker_idle_ms: u32,
    pub camera_video_program: String,
    pub camera_graph_program: String,
    pub camera_max_width: u32,
    pub camera_max_height: u32,
    pub camera_max_fps: u32,
    pub camera_max_devices: usize,
    pub camera_poll_ms: u64,
    pub camera_timeout_ms: u64,
    /// A client camera stays open this long after the last application stopped reading.
    pub camera_idle_stop_ms: u64,
    /// Bounded provider restarts after the native decoder process exits (a
    /// consumer whose buffer negotiation fails ends it); 0 closes the camera.
    pub camera_provider_restarts: u32,
    /// Offer the (single-plane BGRA) source to V4L2-only applications through
    /// PipeWire's V4L2 compatibility library and the mios-camera-v4l2 launcher.
    pub camera_v4l2: bool,
    pub camera_v4l2_library: String,
    /// Empty = the operator's PipeWire runtime (/run/user/<operator_uid>); an absolute
    /// path targets another PipeWire runtime (private synthetic labs).
    pub camera_pipewire_runtime: String,
    pub drive_timeout_ms: u64,
    pub drive_max_devices: usize,
    pub drive_max_entries: usize,
    pub drive_io_kib: u32,
    pub usb_helper_socket: PathBuf,
    pub usb_attach_timeout_ms: u64,
    pub usb_max_transfer_kib: u32,
    pub usb_max_inflight: usize,
    pub bitmap_damage_threshold: u8,
    pub bitmap_slow_queue_ms: f64,
    pub bitmap_min_hz: u32,
    pub slow_ack_ms: f64,
    pub egfx_wait_ms: u64,
    pub max_width: u16,
    pub max_height: u16,
}

impl Default for Native {
    fn default() -> Self {
        Self {
            codec: "avc420".into(),
            encoder: "openh264".into(),
            openh264_library: "auto".into(),
            encoder_threads: 4,
            encoder_complexity: "low".into(),
            initial_bitrate_kbps: 8000,
            min_bitrate_kbps: 1500,
            max_bitrate_kbps: 25000,
            qp_min: 18,
            qp_max: 40,
            refine_static: true,
            frames_in_flight: 3,
            cursor: "composited".into(),
            color_matrix: "bt709-full".into(),
            capture_modifiers: "auto".into(),
            capture_path: "auto".into(),
            convert_threads: 4,
            gpu_priority: "low".into(),
            gpu_guard: false,
            gpu_guard_min_hz: 60,
            auto_reconnect: true,
            auto_reconnect_seconds: 300,
            auth_backoff_seconds: 2,
            keepalive_seconds: 5,
            tcp_send_buffer_kib: 128,
            tcp_notsent_lowat_kib: 16,
            udp_transport: false,
            log_negotiation: true,
            bitmap_hz: 15,
            progressive: true,
            progressive_hz: 0,
            progressive_quant: 8,
            audio_control_program: "pactl".into(),
            audio_server: String::new(),
            audio_recovery_attempts: 60,
            audio_recovery_interval_ms: 500,
            microphone_queue_packets: 8,
            microphone_poll_ms: 500,
            microphone_idle_stop_ms: 3000,
            speaker_packet_ms: 20,
            speaker_max_latency_ms: 200,
            speaker_idle_ms: 500,
            camera_video_program: "gst-launch-1.0".into(),
            camera_graph_program: "pw-dump".into(),
            camera_max_width: 1280,
            camera_max_height: 720,
            camera_max_fps: 30,
            camera_max_devices: 4,
            camera_poll_ms: 500,
            camera_timeout_ms: 10000,
            camera_idle_stop_ms: 3000,
            camera_provider_restarts: 3,
            camera_v4l2: true,
            camera_v4l2_library: "/usr/lib64/pipewire-0.3/v4l2/libpw-v4l2.so".into(),
            camera_pipewire_runtime: String::new(),
            drive_timeout_ms: 10000,
            drive_max_devices: 16,
            drive_max_entries: 4096,
            drive_io_kib: 256,
            usb_helper_socket: PathBuf::from("/run/mios-rdp-usb.sock"),
            usb_attach_timeout_ms: 5000,
            usb_max_transfer_kib: 1024,
            usb_max_inflight: 64,
            bitmap_damage_threshold: 3,
            bitmap_slow_queue_ms: 250.0,
            bitmap_min_hz: 2,
            slow_ack_ms: 250.0,
            egfx_wait_ms: 3000,
            max_width: 4096,
            max_height: 4096,
        }
    }
}

impl Native {
    /// Zero inherits the operator's remote display target instead of imposing
    /// a separate codec cap. A nonzero value is an explicit lower ceiling.
    pub fn progressive_ceiling(&self, target: u32) -> u32 {
        if self.progressive_hz == 0 { target.max(1) } else { self.progressive_hz.min(target).max(1) }
    }
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Redirect {
    pub clipboard: String,
    pub clipboard_max_mb: u64,
    pub touch: bool,
    pub pen: bool,
    pub audio_output: bool,
    pub microphone: bool,
    pub camera: bool,
    pub drives: bool,
    pub location: bool,
    pub timezone: String,
    pub smartcard: bool,
    pub usb: bool,
}

impl Default for Redirect {
    fn default() -> Self {
        Self {
            clipboard: "both".into(),
            clipboard_max_mb: 64,
            touch: true,
            pen: true,
            audio_output: true,
            microphone: true,
            camera: true,
            drives: true,
            location: false,
            timezone: "report".into(),
            smartcard: false,
            usb: false,
        }
    }
}

/// [remote.device_forwarding]: per-session target file and the generic USB policy shared with
/// `mios-gen device-forwarding` (SPICE filter, report). Unknown keys (libvirt inventory) are ignored here.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct DeviceForwarding {
    pub targets_file: String,
    pub default_target: String,
    pub usb: UsbForwarding,
}

impl Default for DeviceForwarding {
    fn default() -> Self {
        Self {
            targets_file: "mios/device-forwarding/targets.json".into(),
            default_target: "auto".into(),
            usb: UsbForwarding::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct UsbForwarding {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub max_devices: usize,
}

impl Default for UsbForwarding {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            deny: vec!["class:09".into(), "class:03".into(), "class:e0".into()],
            max_devices: 4,
        }
    }
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Naming {
    pub touch_device: String,
    pub pen_device: String,
    pub microphone_source_prefix: String,
    pub speaker_sink_prefix: String,
    pub camera_source_prefix: String,
}

impl Default for Naming {
    fn default() -> Self {
        Self {
            touch_device: "MiOS Remote Touch".into(),
            pen_device: "MiOS Remote Pen".into(),
            microphone_source_prefix: "mios-remote-microphone".into(),
            speaker_sink_prefix: "mios-remote-speaker".into(),
            camera_source_prefix: "mios-remote-camera".into(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub listen: String,
    pub operator_uid: u32,
    pub runtime_dir: PathBuf,
    pub stats_path: PathBuf,
    pub tailscale_cidrs: Vec<String>,
    pub allow_lan: bool,
    pub lan_cidrs: Vec<String>,
    pub allow_loopback: bool,
    pub bind_device: Option<String>,
    pub tailscale_interface: String,
    pub tls_protocols: String,
    /// "priv" = cert/key fds from mios-rdp-priv; otherwise read cert_file/key_file directly (tests)
    pub tls_source: String,
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
    /// "priv" = PAM through mios-rdp-priv; "test" only in test-auth builds
    pub auth: String,
    pub priv_socket: PathBuf,
    pub test_user: String,
    pub test_password_file: PathBuf,
    /// test-auth builds only: JSON lines of synthetic RDPEI touch/pen frames (tests T1/T2)
    pub test_input_fifo: PathBuf,
    pub mode: String,
    pub virtual_output: String,
    pub target_hz: u32,
    pub min_hz: u32,
    pub refresh_pacing: String,
    pub keyboard_layout: String,
    pub display_service: Vec<String>,
    pub display_config: PathBuf,
    pub instance_label: String,
    #[serde(default = "d_true")]
    pub input: bool,
    pub native: Native,
    pub redirect: Redirect,
    pub naming: Naming,
    pub device_forwarding: DeviceForwarding,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8300".into(),
            operator_uid: 1000,
            runtime_dir: PathBuf::from("/run/user/1000"),
            stats_path: PathBuf::from("/run/user/1000/mios-rdp/stats.json"),
            tailscale_cidrs: vec!["100.64.0.0/10".into(), "fd7a:115c:a1e0::/48".into()],
            allow_lan: false,
            lan_cidrs: vec![],
            allow_loopback: false,
            bind_device: None,
            tailscale_interface: "tailscale0".into(),
            tls_protocols: "TLSv1.2, TLSv1.3".into(),
            tls_source: "priv".into(),
            cert_file: PathBuf::from("/var/lib/mios-rdp/cert.pem"),
            key_file: PathBuf::from("/var/lib/mios-rdp/key.pem"),
            auth: "priv".into(),
            priv_socket: PathBuf::from("/run/mios-rdp-priv.sock"),
            test_user: String::new(),
            test_password_file: PathBuf::new(),
            test_input_fifo: PathBuf::new(),
            mode: "virtual".into(),
            virtual_output: "HEADLESS-MIOS-RDP".into(),
            target_hz: 90,
            min_hz: 30,
            refresh_pacing: "adaptive".into(),
            keyboard_layout: "us".into(),
            display_service: vec![
                "python3".into(),
                "-I".into(),
                "/usr/libexec/mios/mios-rdp-rfb-bridge".into(),
                "--display-service".into(),
            ],
            display_config: PathBuf::new(),
            instance_label: String::new(),
            input: true,
            native: Native::default(),
            redirect: Redirect::default(),
            naming: Naming::default(),
            device_forwarding: DeviceForwarding::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut c: Config = serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
        if c.display_config.as_os_str().is_empty() {
            c.display_config = path.to_path_buf();
        }
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&mut self) -> Result<()> {
        if !(100..=60000).contains(&self.native.drive_timeout_ms) || !(1..=64).contains(&self.native.drive_max_devices)
            || !(64..=65536).contains(&self.native.drive_max_entries) || !(4..=1024).contains(&self.native.drive_io_kib)
            || self.native.drive_io_kib % 4 != 0 {
            bail!("drive limits: timeout_ms 100..60000, devices 1..64, entries 64..65536, IO 4..1024 KiB aligned to 4 KiB");
        }
        if !(1000..=30000).contains(&self.native.usb_attach_timeout_ms) || !(4..=16384).contains(&self.native.usb_max_transfer_kib)
            || !(1..=1024).contains(&self.native.usb_max_inflight) || !(1..=16).contains(&self.device_forwarding.usb.max_devices)
            || !self.native.usb_helper_socket.is_absolute() {
            bail!("usb limits: attach_timeout_ms 1000..30000, max_transfer_kib 4..16384, max_inflight 1..1024, max_devices 1..16, absolute helper socket");
        }
        if !matches!(self.device_forwarding.default_target.as_str(), "auto" | "none") {
            bail!("[remote.device_forwarding].default_target must be \"auto\" or \"none\"");
        }
        let targets = Path::new(&self.device_forwarding.targets_file);
        if targets.is_absolute() || targets.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            bail!("[remote.device_forwarding].targets_file must be a relative path under the runtime directory");
        }
        crate::remote_usb::Policy::from_config(&self.device_forwarding.usb).map_err(|e| anyhow::anyhow!("[remote.device_forwarding.usb]: {e}"))?;
        let prefix = &self.naming.microphone_source_prefix;
        if !node_prefix_ok(prefix) {
            bail!("microphone source prefix must contain 1..=64 ASCII letters, digits, hyphens or underscores");
        }
        if !node_prefix_ok(&self.naming.speaker_sink_prefix) {
            bail!("speaker sink prefix must contain 1..=64 ASCII letters, digits, hyphens or underscores");
        }
        if self.native.audio_control_program.is_empty() || self.native.audio_control_program.contains('\0') || !(1..=128).contains(&self.native.microphone_queue_packets) {
            bail!("audio_control_program must be nonempty and microphone_queue_packets must be 1..=128");
        }
        if !(250..=2000).contains(&self.native.microphone_poll_ms) || self.native.microphone_idle_stop_ms > 60000 {
            bail!("microphone_poll_ms must be 250..=2000 and microphone_idle_stop_ms 0..=60000");
        }
        let server = &self.native.audio_server;
        if !server.is_empty()
            && (!server.starts_with("unix:/") || server.len() > 512 || server.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()))
        {
            bail!("audio_server must be empty (the operator's PipeWire-Pulse socket) or unix:/<absolute socket path>");
        }
        let n = &self.native;
        if n.audio_recovery_attempts > 1000 || !(100..=10000).contains(&n.audio_recovery_interval_ms) {
            bail!("audio_recovery_attempts must be 0..=1000 and audio_recovery_interval_ms 100..=10000");
        }
        if !(10..=100).contains(&n.speaker_packet_ms) || !(n.speaker_packet_ms..=2000).contains(&n.speaker_max_latency_ms)
            || n.speaker_idle_ms > 10000 {
            bail!("speaker_packet_ms must be 10..=100, speaker_max_latency_ms speaker_packet_ms..=2000 and speaker_idle_ms 0..=10000");
        }
        if !(1..=240).contains(&self.target_hz) {
            bail!("target_hz {} out of 1..240", self.target_hz);
        }
        self.min_hz = self.min_hz.clamp(1, self.target_hz);
        if self.mode != "virtual" && self.mode != "mirror" {
            bail!("mode {} (virtual|mirror)", self.mode);
        }
        if self.mode == "virtual" && !self.virtual_output.starts_with("HEADLESS-") {
            bail!("virtual_output must start with HEADLESS-");
        }
        let n = &mut self.native;
        if n.codec != "avc420" && n.codec != "auto" {
            tracing::warn!("[remote.rdp.native].codec {} not built (Phase 8); using avc420", n.codec);
            n.codec = "avc420".into();
        }
        if n.encoder != "openh264" && n.encoder != "auto" {
            tracing::warn!("[remote.rdp.native].encoder {}: only Cisco OpenH264 is built (operator decision 2026-10-17)", n.encoder);
        }
        n.encoder = "openh264".into();
        n.min_bitrate_kbps = n.min_bitrate_kbps.max(100);
        n.max_bitrate_kbps = n.max_bitrate_kbps.max(n.min_bitrate_kbps);
        n.initial_bitrate_kbps = n.initial_bitrate_kbps.clamp(n.min_bitrate_kbps, n.max_bitrate_kbps);
        n.qp_min = n.qp_min.clamp(0, 51);
        if !(16..=1920).contains(&n.camera_max_width) || !(16..=1080).contains(&n.camera_max_height)
            || !(1..=60).contains(&n.camera_max_fps) || !(1..=8).contains(&n.camera_max_devices)
            || !(250..=2000).contains(&n.camera_poll_ms) || !(2000..=30000).contains(&n.camera_timeout_ms)
            || n.camera_provider_restarts > 8 || n.camera_idle_stop_ms > 60000
            || n.camera_video_program.is_empty() || n.camera_graph_program.is_empty() {
            bail!("invalid native camera program, resolution, FPS, device or timing bounds");
        }
        let absolute = |p: &str| p.starts_with('/') && !p.contains('\0') && !p.split('/').any(|c| c == "..");
        if (n.camera_v4l2 && !absolute(&n.camera_v4l2_library))
            || (!n.camera_pipewire_runtime.is_empty() && !absolute(&n.camera_pipewire_runtime)) {
            bail!("camera_v4l2_library and a nonempty camera_pipewire_runtime must be absolute paths without '..'");
        }
        let prefix=&self.naming.camera_source_prefix;
        if prefix.is_empty() || prefix.len()>48 || !prefix.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_') {
            bail!("invalid camera source prefix");
        }
        n.qp_max = n.qp_max.clamp(n.qp_min, 51);
        n.frames_in_flight = n.frames_in_flight.clamp(1, 16);
        n.bitmap_min_hz = n.bitmap_min_hz.clamp(1, n.bitmap_hz.max(1));
        if n.progressive_hz > 240 || !(6..=15).contains(&n.progressive_quant) {
            bail!("progressive_hz must be 0..=240 and progressive_quant must be 6..=15");
        }
        if n.bitmap_damage_threshold > 16 { bail!("bitmap_damage_threshold must be 0..=16"); }
        if n.tcp_send_buffer_kib > 4096 || n.tcp_notsent_lowat_kib > 4096 {
            bail!("tcp_send_buffer_kib and tcp_notsent_lowat_kib must be 0..=4096");
        }
        n.encoder_threads = n.encoder_threads.clamp(1, 8);
        n.convert_threads = n.convert_threads.clamp(1, 8);
        if !matches!(n.gpu_priority.as_str(), "low" | "normal") {
            bail!("gpu_priority {} (low|normal)", n.gpu_priority);
        }
        if !matches!(n.capture_path.as_str(), "auto" | "cpu" | "gpu") {
            bail!("capture_path {} (auto|cpu|gpu)", n.capture_path);
        }
        if crate::gpu::Matrix::parse(&n.color_matrix).is_none() {
            bail!("color_matrix {} (bt709-full|bt709-limited|bt601-limited)", n.color_matrix);
        }
        if !matches!(self.redirect.clipboard.as_str(), "both" | "to-client" | "to-host" | "off") {
            bail!("[remote.rdp.redirect].clipboard {} (both|to-client|to-host|off)", self.redirect.clipboard);
        }
        Ok(())
    }

    /// Source addresses admitted before a byte is parsed: tailnet, LAN when allow_lan, loopback for
    /// private test instances.
    /// The PipeWire-Pulse server every session-owned audio node is created on.
    pub fn pulse_server(&self) -> String {
        if self.native.audio_server.is_empty() {
            format!("unix:/run/user/{}/pulse/native", self.operator_uid)
        } else {
            self.native.audio_server.clone()
        }
    }

    /// PipeWire runtime directory behind the audio server: PipeWire-Pulse
    /// listens on `<runtime>/pulse/native` next to `<runtime>/pipewire-0`.
    /// Session microphone readers are looked up there.
    pub fn audio_pipewire_runtime(&self) -> PathBuf {
        let server = self.pulse_server();
        let socket = Path::new(server.strip_prefix("unix:").unwrap_or(&server));
        match socket.parent() {
            Some(pulse) if pulse.file_name().is_some_and(|n| n == "pulse") => {
                pulse.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/"))
            }
            _ if !self.native.camera_pipewire_runtime.is_empty() => PathBuf::from(&self.native.camera_pipewire_runtime),
            _ => PathBuf::from(format!("/run/user/{}", self.operator_uid)),
        }
    }

    pub fn peer_allowed(&self, ip: IpAddr) -> bool {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            v4 => v4,
        };
        if ip.is_loopback() {
            return self.allow_loopback;
        }
        let lists: Vec<&String> = if self.allow_lan {
            self.tailscale_cidrs.iter().chain(self.lan_cidrs.iter()).collect()
        } else {
            self.tailscale_cidrs.iter().collect()
        };
        lists.into_iter().any(|c| cidr_contains(c, ip))
    }
}

fn node_prefix_ok(prefix: &str) -> bool {
    !prefix.is_empty() && prefix.len() <= 64 && prefix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn cidr_contains(cidr: &str, ip: IpAddr) -> bool {
    let (net, bits) = match cidr.split_once('/') {
        Some((n, b)) => (n, b.parse::<u32>().ok()),
        None => (cidr, None),
    };
    let Ok(net) = net.parse::<IpAddr>() else { return false };
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(a)) => {
            let b = bits.unwrap_or(32).min(32);
            let m = if b == 0 { 0 } else { u32::MAX << (32 - b) };
            (u32::from(n) & m) == (u32::from(a) & m)
        }
        (IpAddr::V6(n), IpAddr::V6(a)) => {
            let b = bits.unwrap_or(128).min(128);
            let m = if b == 0 { 0 } else { u128::MAX << (128 - b) };
            (u128::from(n) & m) == (u128::from(a) & m)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailnet_only_by_default() {
        let c = Config::default();
        assert!(c.peer_allowed("100.64.0.124".parse().unwrap()));
        assert!(c.peer_allowed("fd7a:115c:a1e0::1234".parse().unwrap()));
        assert!(!c.peer_allowed("192.168.1.20".parse().unwrap()));
        assert!(!c.peer_allowed("127.0.0.1".parse().unwrap()));
        assert!(!c.peer_allowed("8.8.8.8".parse().unwrap()));
        assert!(!c.peer_allowed("::ffff:8.8.8.8".parse().unwrap()));
        assert!(c.peer_allowed("::ffff:100.64.0.1".parse().unwrap()));
    }

    #[test]
    fn loopback_and_lan_are_opt_in() {
        let mut c = Config { allow_loopback: true, ..Config::default() };
        assert!(c.peer_allowed("127.0.0.1".parse().unwrap()));
        assert!(c.peer_allowed("::1".parse().unwrap()));
        c.lan_cidrs = vec!["192.168.0.0/16".into()];
        assert!(!c.peer_allowed("192.168.1.20".parse().unwrap()));
        c.allow_lan = true;
        assert!(c.peer_allowed("192.168.1.20".parse().unwrap()));
    }

    #[test]
    fn defaults_validate() {
        let mut c = Config::default();
        c.validate().unwrap();
        assert_eq!(c.native.encoder, "openh264");
        let mut bad = Config { mode: "x".into(), ..Config::default() };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn microphone_endpoint_settings_are_bounded() {
        for packets in [1, 8, 128] {
            let mut cfg = Config::default(); cfg.native.microphone_queue_packets = packets;
            cfg.validate().unwrap();
        }
        for packets in [0, 129] {
            let mut cfg = Config::default(); cfg.native.microphone_queue_packets = packets;
            assert!(cfg.validate().unwrap_err().to_string().contains("microphone_queue_packets"));
        }
        for name in ["", "../audio", "source name", "source\0"] {
            let mut cfg = Config::default(); cfg.naming.microphone_source_prefix = name.into();
            assert!(cfg.validate().unwrap_err().to_string().contains("microphone source prefix"));
        }
        let mut cfg = Config::default(); cfg.native.audio_control_program.clear();
        assert!(cfg.validate().is_err());
        for (poll, idle, ok) in [(500, 3000, true), (250, 0, true), (2000, 60000, true), (249, 3000, false), (2001, 3000, false), (500, 60001, false)] {
            let mut cfg = Config::default();
            (cfg.native.microphone_poll_ms, cfg.native.microphone_idle_stop_ms) = (poll, idle);
            assert_eq!(cfg.validate().is_ok(), ok, "{poll} {idle}");
        }
    }
    #[test]
    fn speaker_and_recovery_settings_are_bounded() {
        let cfg = Config::default();
        assert_eq!(cfg.pulse_server(), "unix:/run/user/1000/pulse/native");
        let mut custom = Config::default();
        custom.native.audio_server = "unix:/run/user/1000/mios-audio-lab/pulse/native".into();
        custom.validate().unwrap();
        assert_eq!(custom.pulse_server(), "unix:/run/user/1000/mios-audio-lab/pulse/native");
        for server in ["tcp:127.0.0.1:4713", "unix:relative", "unix:/a b", "unix:/a\nb"] {
            let mut c = Config::default(); c.native.audio_server = server.into();
            assert!(c.validate().unwrap_err().to_string().contains("audio_server"), "{server}");
        }
        for name in ["", "../speaker", "speaker sink", "s\0"] {
            let mut c = Config::default(); c.naming.speaker_sink_prefix = name.into();
            assert!(c.validate().unwrap_err().to_string().contains("speaker sink prefix"), "{name:?}");
        }
        for (packet, latency, idle, ok) in [(20, 200, 500, true), (10, 10, 0, true), (100, 2000, 10000, true),
            (9, 200, 500, false), (101, 200, 500, false), (20, 19, 500, false), (20, 2001, 500, false), (20, 200, 10001, false)] {
            let mut c = Config::default();
            (c.native.speaker_packet_ms, c.native.speaker_max_latency_ms, c.native.speaker_idle_ms) = (packet, latency, idle);
            assert_eq!(c.validate().is_ok(), ok, "{packet} {latency} {idle}");
        }
        for (attempts, interval, ok) in [(0, 500, true), (1000, 100, true), (1001, 500, false), (60, 99, false), (60, 10001, false)] {
            let mut c = Config::default();
            (c.native.audio_recovery_attempts, c.native.audio_recovery_interval_ms) = (attempts, interval);
            assert_eq!(c.validate().is_ok(), ok, "{attempts} {interval}");
        }
    }

    #[test]
    fn native_drive_limits_reject_unbounded_or_unaligned_values() {
        let mut cfg=Config::default();cfg.validate().unwrap();
        cfg.native.drive_io_kib=17;assert!(cfg.validate().unwrap_err().to_string().contains("drive limits"));
        cfg.native.drive_io_kib=16;cfg.native.drive_timeout_ms=99;assert!(cfg.validate().is_err());
        cfg.native.drive_timeout_ms=100;cfg.native.drive_max_devices=65;assert!(cfg.validate().is_err());
        cfg.native.drive_max_devices=16;cfg.native.drive_max_entries=63;assert!(cfg.validate().is_err());
    }

    #[test]
    fn bitmap_noise_threshold_has_an_exact_mode_and_bounded_loss() {
        for threshold in [0,3,16] {
            let mut c=Config::default();c.native.bitmap_damage_threshold=threshold;
            c.validate().unwrap();assert_eq!(c.native.bitmap_damage_threshold,threshold);
        }
        let mut bad=Config::default();bad.native.bitmap_damage_threshold=17;
        assert!(bad.validate().unwrap_err().to_string().contains("bitmap_damage_threshold"));
    }

    #[test]
    fn tcp_queue_settings_allow_defaults_and_reject_excessive_buffers() {
        for value in [0, 16, 128, 4096] {
            let mut c=Config::default();
            c.native.tcp_send_buffer_kib=value; c.native.tcp_notsent_lowat_kib=value;
            c.validate().unwrap();
        }
        for send_buffer in [true, false] {
            let mut c=Config::default();
            if send_buffer { c.native.tcp_send_buffer_kib=4097; }
            else { c.native.tcp_notsent_lowat_kib=4097; }
            assert!(c.validate().unwrap_err().to_string().contains("tcp_"));
        }
    }

    #[test]
    fn camera_compatibility_paths_must_be_absolute() {
        let mut c = Config::default();
        c.validate().unwrap();
        assert!(c.native.camera_v4l2 && c.native.camera_pipewire_runtime.is_empty());
        for bad in ["libpw-v4l2.so", "/usr/lib64/../tmp/x.so", ""] {
            let mut c = Config::default();
            c.native.camera_v4l2_library = bad.into();
            assert!(c.validate().unwrap_err().to_string().contains("camera_v4l2_library"));
        }
        let mut off = Config::default();
        off.native.camera_v4l2 = false;
        off.native.camera_v4l2_library.clear();
        off.validate().unwrap();
        let mut rt = Config::default();
        rt.native.camera_pipewire_runtime = "relative/rt".into();
        assert!(rt.validate().is_err());
        rt.native.camera_pipewire_runtime = "/run/user/1000/mios-nested-desktop-1".into();
        rt.validate().unwrap();
        let mut restarts = Config::default();
        assert_eq!(restarts.native.camera_provider_restarts, 3);
        restarts.native.camera_provider_restarts = 0;
        restarts.validate().unwrap();
        restarts.native.camera_provider_restarts = 9;
        assert!(restarts.validate().is_err());
        let mut idle = Config::default();
        assert_eq!(idle.native.camera_idle_stop_ms, 3000);
        idle.native.camera_idle_stop_ms = 0;
        idle.validate().unwrap();
        idle.native.camera_idle_stop_ms = 60001;
        assert!(idle.validate().is_err());
    }

    #[test]
    fn microphone_readers_are_looked_up_behind_the_audio_server() {
        let mut c = Config::default();
        assert_eq!(c.audio_pipewire_runtime(), PathBuf::from("/run/user/1000"));
        c.native.audio_server = "unix:/run/user/1000/mios-nested-desktop-7/pulse/native".into();
        assert_eq!(c.audio_pipewire_runtime(), PathBuf::from("/run/user/1000/mios-nested-desktop-7"));
        c.native.audio_server = "unix:/var/tmp/lab/a/native".into();
        assert_eq!(c.audio_pipewire_runtime(), PathBuf::from("/run/user/1000"));
        c.native.camera_pipewire_runtime = "/var/tmp/lab/a".into();
        assert_eq!(c.audio_pipewire_runtime(), PathBuf::from("/var/tmp/lab/a"));
    }

    #[test]
    fn bind_device_defaults() {
        let c = Config::default();
        assert_eq!(c.bind_device, None);
        assert_eq!(c.tailscale_interface, "tailscale0");
    }

    #[test]
    fn progressive_quality_and_rate_are_bounded_and_configurable() {
        for (hz, quant) in [(0,8), (1,6), (30,8), (240,15)] {
            let mut c=Config::default();
            c.native.progressive_hz=hz; c.native.progressive_quant=quant;
            c.validate().unwrap();
            assert_eq!(c.native.progressive_hz,hz); assert_eq!(c.native.progressive_quant,quant);
        }
        for (hz, quant) in [(241,8), (30,5), (30,16)] {
            let mut c=Config::default();
            c.native.progressive_hz=hz; c.native.progressive_quant=quant;
            assert!(c.validate().unwrap_err().to_string().contains("progressive_"));
        }
        let mut n=Native::default();
        assert_eq!(n.progressive_ceiling(90),90);
        assert_eq!(n.progressive_ceiling(144),144);
        n.progressive_hz=30;
        assert_eq!(n.progressive_ceiling(90),30);
        assert_eq!(n.progressive_ceiling(15),15);
    }
}
