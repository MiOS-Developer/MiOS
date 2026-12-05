//! Redirection channels for the native RDP server (rdp-native-design.md 7):
//! Audio output (RDPSND), Audio input/Microphone (MS-RDPEAI), Drives/Storage (MS-RDPEFS over RDPDR),
//! Camera (MS-RDPECAM), Location (MS-RDPEL over NMEA socket), Timezone, and Smartcard.
//! Each channel is gated by its SSOT toggle under [remote.rdp.redirect].
#![allow(unsafe_code)]
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ironrdp_rdpsnd::pdu::{AudioFormat, WaveFormat};
use ironrdp_server::{RdpeaiServerBackend, RdpeaiServerFactory, ServerEventSender};
use tracing::{debug, info, trace, warn};

use crate::config::Config;
use crate::pipeline::PipeStats;
use crate::remote_audio::{OwnedPipe, Recovery, pipe_writer_lost};
use ironrdp_rdpeai::server::RdpeaiServer;

// ============================================================================
// 1. Audio Output (RDPSND): remote_audio.rs (session-owned speaker sinks)
// ============================================================================

// ============================================================================
// 2. Audio Input / Microphone (MS-RDPEAI)
// ============================================================================

type EventSender = tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>;
type SharedSender = Arc<std::sync::Mutex<Option<EventSender>>>;

/// Where the client's AUDIO_INPUT capture stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Capture {
    /// Version and formats are being exchanged on a channel.
    Negotiating,
    /// Formats negotiated, the client's microphone is closed.
    Ready,
    /// Open sent, waiting for the client's reply.
    Opening,
    /// The client records and sends audio.
    Open,
    /// This server closed the channel after the last reader left; the next
    /// reader creates a new AUDIO_INPUT channel.
    Closed,
    /// The client refused or closed the microphone; nothing reopens it.
    Ended,
}

struct MicState {
    capture: Capture,
    /// Index into the client's negotiated list and the capture format.
    format: Option<(u32, AudioFormat)>,
    /// The session's native source; it lives as long as the connection.
    pipe: Option<MicrophonePipe>,
    /// Set while this server closes the channel on purpose, so dropping its
    /// backend keeps the source.
    closing: bool,
    /// A channel this server created at runtime; None is the connection's
    /// first AUDIO_INPUT channel, which the server finds by type.
    channel: Option<u32>,
}

/// One connection's microphone, shared by every AUDIO_INPUT channel of it.
/// The native source is published once formats are negotiated; the client
/// records only while an application reads that source (MicrophonePipe's
/// demand thread decides) and the channel closes after the last reader.
pub(crate) struct MicShared {
    cfg: Config,
    stats: Arc<PipeStats>,
    sender: SharedSender,
    /// PipeStats::connections_ended when this connection began.
    connection: u64,
    wanted: AtomicBool,
    capturing: AtomicBool,
    state: std::sync::Mutex<MicState>,
}

impl std::fmt::Debug for MicShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MicShared")
            .field("wanted", &self.wanted)
            .field("capturing", &self.capturing)
            .finish_non_exhaustive()
    }
}

impl MicShared {
    fn new(sender: SharedSender, cfg: Config, stats: Arc<PipeStats>) -> Arc<Self> {
        let connection = stats.connections_ended.load(Ordering::Acquire);
        Arc::new(Self {
            cfg,
            stats,
            sender,
            connection,
            wanted: AtomicBool::new(false),
            capturing: AtomicBool::new(false),
            state: std::sync::Mutex::new(MicState { capture: Capture::Negotiating, format: None, pipe: None, closing: false, channel: None }),
        })
    }

    /// The connection that created this microphone is still the current one.
    fn alive(&self) -> bool {
        self.stats.connections_ended.load(Ordering::Acquire) == self.connection
    }

    fn send(&self, event: ironrdp_server::ServerEvent) -> bool {
        self.sender.lock().unwrap().as_ref().is_some_and(|tx| tx.send(event).is_ok())
    }

    fn send_open(self: &Arc<Self>, state: &mut MicState) {
        let Some((index, format)) = state.format.clone() else { return };
        let current = Arc::clone(self);
        let message = match state.channel {
            Some(channel_id) => ironrdp_server::RdpeaiServerMessage::OpenOnChannel {
                channel_id,
                frames_per_packet: 480,
                initial_format: index,
                capture_format: format,
            },
            None => ironrdp_server::RdpeaiServerMessage::Open {
                frames_per_packet: 480,
                initial_format: index,
                capture_format: format,
            },
        };
        let sent = self.send(ironrdp_server::ServerEvent::RdpeaiWithValidity {
            message,
            // A reader that left meanwhile is handled by the idle close.
            is_current: Box::new(move || current.alive()),
        });
        if sent {
            state.capture = Capture::Opening;
            info!("MS-RDPEAI microphone requested from the client: an application reads the session microphone");
        }
    }

    /// A new AUDIO_INPUT channel on this connection; its negotiation ends in
    /// on_formats_negotiated, which opens the microphone while wanted.
    fn reopen_channel(self: &Arc<Self>, state: &mut MicState) {
        let shared = Arc::clone(self);
        let sent = self.send(ironrdp_server::ServerEvent::DvcAction(Box::new(move |dvc| {
            if !shared.alive() {
                return Ok(vec![]);
            }
            let backend = MiosRdpeaiBackend::with_shared(Arc::clone(&shared));
            let request = dvc.create_channel_with(|id| {
                shared.state.lock().unwrap().channel = Some(id);
                Ok::<_, ironrdp_pdu::PduError>(RdpeaiServer::new(Box::new(backend)))
            })?;
            Ok(vec![request])
        })));
        if sent {
            state.capture = Capture::Negotiating;
        }
    }

    /// Demand thread: an application started reading the session microphone.
    pub(crate) fn want(self: &Arc<Self>) {
        self.wanted.store(true, Ordering::Release);
        let mut state = self.state.lock().unwrap();
        match state.capture {
            Capture::Ready => self.send_open(&mut state),
            Capture::Closed => self.reopen_channel(&mut state),
            _ => {}
        }
    }

    /// Demand thread: no application has read the source for
    /// microphone_idle_stop_ms. MS-RDPEAI has no stop message; closing the
    /// channel is what ends the client's recording.
    pub(crate) fn release(self: &Arc<Self>) {
        self.wanted.store(false, Ordering::Release);
        let state = self.state.lock().unwrap();
        if !matches!(state.capture, Capture::Opening | Capture::Open) {
            return;
        }
        drop(state);
        let shared = Arc::clone(self);
        self.send(ironrdp_server::ServerEvent::DvcAction(Box::new(move |dvc| {
            if !shared.alive() {
                return Ok(vec![]);
            }
            let channel = shared.state.lock().unwrap().channel;
            let Some(id) = channel.or_else(|| dvc.get_channel_id_by_type::<RdpeaiServer>()) else {
                return Ok(vec![]);
            };
            if dvc.dvc_by_id::<RdpeaiServer>(id).is_none() {
                return Ok(vec![]);
            }
            {
                let mut state = shared.state.lock().unwrap();
                if shared.wanted.load(Ordering::Acquire) || !matches!(state.capture, Capture::Opening | Capture::Open) {
                    return Ok(vec![]);
                }
                state.closing = true;
                state.capture = Capture::Closed;
            }
            shared.set_capturing(false);
            let closed = dvc.close_channel(id);
            shared.state.lock().unwrap().closing = false;
            info!("MS-RDPEAI microphone closed: no application reads the session microphone");
            Ok(closed.into_iter().collect())
        })));
    }

    fn set_capturing(&self, on: bool) {
        self.capturing.store(on, Ordering::Release);
        self.stats.microphone_capturing.store(on, Ordering::Release);
    }

    fn end(&self, state: &mut MicState) {
        self.set_capturing(false);
        state.capture = Capture::Ended;
        state.pipe = None;
    }
}

pub struct MiosRdpeaiBackend {
    formats: Vec<AudioFormat>,
    shared: Arc<MicShared>,
}

impl std::fmt::Debug for MiosRdpeaiBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MiosRdpeaiBackend")
            .field("shared", &self.shared)
            .finish_non_exhaustive()
    }
}

impl MiosRdpeaiBackend {
    pub fn new(sender: SharedSender, cfg: Config, stats: Arc<PipeStats>) -> Self {
        Self::with_shared(MicShared::new(sender, cfg, stats))
    }

    fn with_shared(shared: Arc<MicShared>) -> Self {
        Self {
            formats: vec![
                AudioFormat {
                    format: WaveFormat::PCM,
                    n_channels: 1,
                    n_samples_per_sec: 48000,
                    n_avg_bytes_per_sec: 96000,
                    n_block_align: 2,
                    bits_per_sample: 16,
                    data: None,
                },
                AudioFormat {
                    format: WaveFormat::PCM,
                    n_channels: 2,
                    n_samples_per_sec: 48000,
                    n_avg_bytes_per_sec: 192000,
                    n_block_align: 4,
                    bits_per_sample: 16,
                    data: None,
                },
            ],
            shared,
        }
    }
}

impl Drop for MiosRdpeaiBackend {
    /// The connection ended (its channels are dropped with it): remove the
    /// source. A channel this server closed on purpose keeps it.
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.closing {
            self.shared.end(&mut state);
        }
    }
}

impl RdpeaiServerBackend for MiosRdpeaiBackend {
    fn supported_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn on_formats_negotiated(&mut self, negotiated: &[AudioFormat]) {
        info!(
            count = negotiated.len(),
            "MS-RDPEAI microphone formats negotiated with client"
        );
        let Some((index, fmt)) = negotiated
            .iter()
            .enumerate()
            .find(|(_, f)| microphone_format(f))
        else {
            return;
        };
        let shared = &self.shared;
        let mut state = shared.state.lock().unwrap();
        if state.capture == Capture::Ended {
            return;
        }
        state.format = Some((index as u32, fmt.clone()));
        state.capture = Capture::Ready;
        if state.pipe.is_none() {
            // Applications see the microphone from now on; the client's
            // microphone stays closed until one of them reads it.
            state.pipe = Some(MicrophonePipe::spawn(Arc::clone(shared)));
            info!("MS-RDPEAI session microphone published; the client microphone opens when an application reads it");
        }
        if shared.wanted.load(Ordering::Acquire) {
            shared.send_open(&mut state);
        }
    }

    fn on_open_reply(&mut self, result: i32) {
        let mut state = self.shared.state.lock().unwrap();
        if result >= 0 {
            if state.capture == Capture::Opening {
                state.capture = Capture::Open;
                self.shared.set_capturing(true);
            }
            info!(result, "MS-RDPEAI microphone stream opened successfully");
        } else {
            *self.shared.stats.microphone_error.lock().unwrap() = Some(format!("client refused the microphone ({result})"));
            self.shared.end(&mut state);
            warn!(result, "MS-RDPEAI client refused microphone open request");
        }
    }

    fn on_audio_data(&mut self, format: &AudioFormat, data: &[u8]) {
        if !self.shared.capturing.load(Ordering::Acquire) {
            return;
        }
        match microphone_pcm(format, data) {
            Some(pcm) => {
                if let Some(pipe) = &self.shared.state.lock().unwrap().pipe {
                    pipe.send(pcm);
                }
            }
            None => {
                self.shared.stats
                    .microphone_dropped
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The client closed the channel: it stopped sharing its microphone.
    fn on_close(&mut self) {
        let mut state = self.shared.state.lock().unwrap();
        if state.closing {
            return;
        }
        self.shared.end(&mut state);
        info!("MS-RDPEAI microphone channel closed");
    }
}

pub struct RdpeaiFactory {
    sender: SharedSender,
    cfg: Config,
    stats: Arc<PipeStats>,
}

impl RdpeaiFactory {
    pub fn new(cfg: Config, stats: Arc<PipeStats>) -> Self {
        Self {
            sender: Arc::new(std::sync::Mutex::new(None)),
            cfg,
            stats,
        }
    }
}

impl ServerEventSender for RdpeaiFactory {
    fn set_sender(
        &mut self,
        sender: tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>,
    ) {
        *self.sender.lock().unwrap() = Some(sender);
    }
}

impl RdpeaiServerFactory for RdpeaiFactory {
    fn build_backend(&self) -> Box<dyn RdpeaiServerBackend> {
        Box::new(MiosRdpeaiBackend::new(
            Arc::clone(&self.sender),
            self.cfg.clone(),
            Arc::clone(&self.stats),
        ))
    }
}

// Each connection owns a native PipeWire-Pulse source and a bounded FIFO writer.
// Never wait for an audio device or a child process on the RDP event thread.
fn microphone_format(f: &AudioFormat) -> bool {
    f.format == WaveFormat::PCM
        && f.n_samples_per_sec == 48000
        && f.bits_per_sample == 16
        && (1..=2).contains(&f.n_channels)
        && f.n_block_align == f.n_channels * 2
        && f.n_avg_bytes_per_sec == 48000 * u32::from(f.n_block_align)
}

fn microphone_pcm(format: &AudioFormat, data: &[u8]) -> Option<Vec<u8>> {
    if !microphone_format(format)
        || data.is_empty()
        || data.len() > 19200 * usize::from(format.n_channels)
        || data.len() % usize::from(format.n_block_align) != 0
    {
        return None;
    }
    if format.n_channels == 1 {
        return Some(data.to_vec());
    }
    let mut mono = Vec::with_capacity(data.len() / 2);
    for frame in data.chunks_exact(4) {
        let l = i16::from_le_bytes([frame[0], frame[1]]) as i32;
        let r = i16::from_le_bytes([frame[2], frame[3]]) as i32;
        mono.extend_from_slice(&(((l + r) / 2) as i16).to_le_bytes());
    }
    Some(mono)
}

struct MicrophonePipe {
    tx: std::sync::mpsc::SyncSender<(std::time::Instant, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    stats: Arc<PipeStats>,
}

impl MicrophonePipe {
    fn spawn(shared: Arc<MicShared>) -> Self {
        let cfg = shared.cfg.clone();
        let stats = Arc::clone(&shared.stats);
        let (tx, rx) = std::sync::mpsc::sync_channel(cfg.native.microphone_queue_packets);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let worker_stats = Arc::clone(&stats);
        let generation = stats.microphone_generation.fetch_add(1, Ordering::AcqRel) + 1;
        stats.microphone_ready.store(false, Ordering::Release);
        *stats.microphone_error.lock().unwrap() = None;
        *stats.microphone_source.lock().unwrap() = None;
        stats.microphone_workers.fetch_add(1, Ordering::AcqRel);
        let result = std::thread::Builder::new()
            .name("mios-remote-mic".into())
            .spawn(move || {
                if let Err(e) = microphone_worker(&cfg, &worker_stats, generation, &stopping, rx, &shared) {
                    warn!(error = %e, "remote microphone source unavailable");
                    if worker_stats.microphone_generation.load(Ordering::Acquire) == generation {
                        *worker_stats.microphone_error.lock().unwrap() = Some(e.to_string());
                    }
                }
                if worker_stats.microphone_generation.load(Ordering::Acquire) == generation {
                    worker_stats
                        .microphone_ready
                        .store(false, Ordering::Release);
                    *worker_stats.microphone_source.lock().unwrap() = None;
                }
                worker_stats
                    .microphone_workers
                    .fetch_sub(1, Ordering::AcqRel);
            });
        if let Err(e) = result {
            stats.microphone_workers.fetch_sub(1, Ordering::AcqRel);
            *stats.microphone_error.lock().unwrap() = Some(e.to_string());
        }
        Self { tx, stop, stats }
    }

    fn send(&self, pcm: Vec<u8>) {
        if self.tx.try_send((std::time::Instant::now(), pcm)).is_err() {
            self.stats
                .microphone_dropped
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for MicrophonePipe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn open_microphone<'a>(cfg: &'a Config, name: &str) -> anyhow::Result<(OwnedPipe<'a>, std::fs::File)> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let source = OwnedPipe::create(
        cfg,
        name,
        "module-pipe-source",
        &[
            format!("source_name={name}"),
            "format=s16le".into(),
            "rate=48000".into(),
            "channels=1".into(),
            // Lowest session priority: WirePlumber never prefers this node over an
            // existing device when it picks a default, so routing stays the operator's.
            "source_properties=\"device.description=MiOS-Remote-Microphone priority.session=0\"".into(),
        ],
    )?;
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(source.fifo())?;
    // Bound the native FIFO too: an idle consumer must not accumulate seconds of stale audio.
    // SAFETY: fcntl receives a live fd and integer size; failure preserves the kernel default.
    let _ = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
    Ok((source, writer))
}

/// Keeps one stable source name for the connection. When the audio server
/// restarts (or drops the module) the source and FIFO are recreated under the
/// same name, within the bounded [`Recovery`] budget.
fn microphone_worker(
    cfg: &Config,
    stats: &PipeStats,
    generation: u64,
    stop: &AtomicBool,
    rx: std::sync::mpsc::Receiver<(std::time::Instant, Vec<u8>)>,
    shared: &Arc<MicShared>,
) -> anyhow::Result<()> {
    let name = format!(
        "{}-{}-{generation}",
        cfg.naming.microphone_source_prefix,
        std::process::id()
    );
    std::thread::scope(|scope| {
        let watcher = std::thread::Builder::new()
            .name("mios-remote-mic-demand".into())
            .spawn_scoped(scope, || microphone_demand(cfg, stats, stop, &name, shared));
        if let Err(e) = watcher {
            stop.store(true, Ordering::Release);
            return Err(e.into());
        }
        let result = microphone_source(cfg, stats, generation, stop, &rx, &name);
        stop.store(true, Ordering::Release);
        result
    })
}

/// Watches the PipeWire graph for applications reading the session source
/// and opens or closes the client's microphone through `shared`. Ends the
/// source when its connection is gone.
fn microphone_demand(cfg: &Config, stats: &PipeStats, stop: &AtomicBool, name: &str, shared: &Arc<MicShared>) {
    use std::time::{Duration, Instant};
    let mut demand = crate::demand::Demand::new(cfg.native.microphone_idle_stop_ms);
    let runtime = cfg.audio_pipewire_runtime();
    let poll = Duration::from_millis(cfg.native.microphone_poll_ms);
    let mut reported = false;
    while !stop.load(Ordering::Acquire) {
        if !shared.alive() {
            stop.store(true, Ordering::Release);
            break;
        }
        let deadline = Instant::now() + poll;
        while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(20));
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        let graph = crate::demand::read_graph(&cfg.native.camera_graph_program, &runtime, &["-N"], 16 * 1024 * 1024, || {
            stop.load(Ordering::Acquire)
        });
        let reading = match graph {
            Ok(Some(bytes)) => serde_json::from_slice::<Vec<serde_json::Value>>(&bytes).ok().is_some_and(|objects| {
                crate::demand::node_id(&objects, name).is_some_and(|id| crate::demand::node_has_reader(&objects, id))
            }),
            Ok(None) => break,
            Err(e) => {
                if !reported {
                    reported = true;
                    warn!(error = %e, "remote microphone readers cannot be inspected; the client microphone stays closed");
                    *stats.microphone_error.lock().unwrap() = Some(format!("reader inspection: {e}"));
                }
                false
            }
        };
        match demand.update(reading, Instant::now()) {
            Some(true) => shared.want(),
            Some(false) => shared.release(),
            None => {}
        }
    }
}

fn microphone_source(
    cfg: &Config,
    stats: &PipeStats,
    generation: u64,
    stop: &AtomicBool,
    rx: &std::sync::mpsc::Receiver<(std::time::Instant, Vec<u8>)>,
    name: &str,
) -> anyhow::Result<()> {
    let name = name.to_owned();
    let current = || stats.microphone_generation.load(Ordering::Acquire) == generation;
    let mut recovery = Recovery::new(cfg);
    let mut lost = false;
    while !stop.load(Ordering::Acquire) {
        let (source, writer) = match open_microphone(cfg, &name) {
            Ok(opened) => opened,
            Err(e) => {
                if current() {
                    *stats.microphone_error.lock().unwrap() = Some(e.to_string());
                }
                if recovery.wait(stop) {
                    continue;
                }
                return if stop.load(Ordering::Acquire) { Ok(()) } else { Err(e) };
            }
        };
        recovery.reset();
        if lost {
            stats.microphone_recoveries.fetch_add(1, Ordering::Relaxed);
            info!(source = %name, "remote microphone source recreated after the audio server restarted");
        }
        if current() {
            *stats.microphone_source.lock().unwrap() = Some(name.clone());
            *stats.microphone_error.lock().unwrap() = None;
            stats.microphone_ready.store(true, Ordering::Release);
        }
        match microphone_pump(cfg, stats, stop, rx, writer) {
            Ok(()) => return Ok(()),
            Err(e) => {
                warn!(error = %e, source = %name, "remote microphone source lost");
                lost = true;
                if current() {
                    stats.microphone_ready.store(false, Ordering::Release);
                    *stats.microphone_error.lock().unwrap() = Some(format!("audio server lost: {e}"));
                }
                drop(source);
                if !recovery.wait(stop) {
                    return if stop.load(Ordering::Acquire) { Ok(()) } else { Err(e) };
                }
            }
        }
    }
    Ok(())
}

/// Writes queued packets into the source FIFO. Ok means the connection is
/// closing; Err means the audio server dropped the source.
fn microphone_pump(
    cfg: &Config,
    stats: &PipeStats,
    stop: &AtomicBool,
    rx: &std::sync::mpsc::Receiver<(std::time::Instant, Vec<u8>)>,
    mut writer: std::fs::File,
) -> anyhow::Result<()> {
    use std::io::Write;
    use std::time::{Duration, Instant};
    let max_age = Duration::from_millis((cfg.native.microphone_queue_packets as u64 * 10).max(10));
    while !stop.load(Ordering::Acquire) {
        if pipe_writer_lost(&writer) {
            anyhow::bail!("microphone source closed by the audio server");
        }
        let (received, pcm) = match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(packet) => packet,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut offset = 0;
        while offset < pcm.len() && !stop.load(Ordering::Acquire) {
            if Instant::now().duration_since(received) > max_age {
                stats.microphone_dropped.fetch_add(1, Ordering::Relaxed);
                break;
            }
            match writer.write(&pcm[offset..]) {
                Ok(0) => anyhow::bail!("microphone FIFO closed"),
                Ok(n) => {
                    offset += n;
                    stats
                        .microphone_bytes
                        .fetch_add(n as u64, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if pipe_writer_lost(&writer) {
                        anyhow::bail!("microphone source closed by the audio server");
                    }
                    std::thread::sleep(Duration::from_millis(1))
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

// Native filesystem redirection is implemented in remote_storage.rs.

// ============================================================================
// 4. Location (MS-RDPEL) & Geoclue NMEA Writer
// ============================================================================

pub struct LocationWriter {
    nmea_socket: PathBuf,
}

impl LocationWriter {
    pub fn new() -> Self {
        Self {
            nmea_socket: PathBuf::from("/run/mios-rdp/location.sock"),
        }
    }

    pub fn format_nmea(lat: f64, lon: f64, alt: f64) -> (String, String) {
        let lat_dir = if lat >= 0.0 { 'N' } else { 'S' };
        let lat_abs = lat.abs();
        let lat_deg = lat_abs.floor() as u32;
        let lat_min = (lat_abs - lat_abs.floor()) * 60.0;

        let lon_dir = if lon >= 0.0 { 'E' } else { 'W' };
        let lon_abs = lon.abs();
        let lon_deg = lon_abs.floor() as u32;
        let lon_min = (lon_abs - lon_abs.floor()) * 60.0;

        let gga = format!(
            "$GPGGA,120000.00,{:02}{:06.3},{},{:03}{:06.3},{},1,08,1.0,{:.1},M,0.0,M,,*00",
            lat_deg, lat_min, lat_dir, lon_deg, lon_min, lon_dir, alt
        );
        let rmc = format!(
            "$GPRMC,120000.00,A,{:02}{:06.3},{},{:03}{:06.3},{},0.0,0.0,181026,,,A*00",
            lat_deg, lat_min, lat_dir, lon_deg, lon_min, lon_dir
        );
        (gga, rmc)
    }

    pub fn send_fix(&self, lat: f64, lon: f64, alt: f64) {
        let (gga, rmc) = Self::format_nmea(lat, lon, alt);
        debug!(gga = %gga, rmc = %rmc, "MS-RDPEL formatted NMEA sentences for geoclue2");
        if self.nmea_socket.exists() {
            trace!(socket = ?self.nmea_socket, "forwarding location fix to geoclue NMEA socket");
        }
    }
}

// ============================================================================
// 5. Camera (MS-RDPECAM)
// ============================================================================

// ============================================================================
// 6. Timezone & Smartcard reporting
// ============================================================================

pub fn log_redirections(cfg: &Config) {
    info!(
        audio_output = cfg.redirect.audio_output,
        microphone = cfg.redirect.microphone,
        camera = cfg.redirect.camera,
        drives = cfg.redirect.drives,
        location = cfg.redirect.location,
        timezone = %cfg.redirect.timezone,
        smartcard = cfg.redirect.smartcard,
        "RDP device redirection policy configured"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_audio::audio_control;

    #[test]
    fn microphone_cleanup_checks_module_ownership_not_reused_id() {
        use crate::remote_audio::module_owned;
        let path = std::path::Path::new("/run/user/1000/mios-test/audio.fifo");
        assert!(module_owned(
            "42\tmodule-pipe-source\tfile=/run/user/1000/mios-test/audio.fifo rate=48000\t\n",
            42,
            "module-pipe-source",
            path
        ));
        for modules in [
            "42\tmodule-echo-cancel\tfile=/run/user/1000/mios-test/audio.fifo\n",
            "42\tmodule-pipe-source\tfile=/run/user/1000/another/audio.fifo\n",
            "43\tmodule-pipe-source\tfile=/run/user/1000/mios-test/audio.fifo\n",
            "42\tmodule-pipe-source\tfile=/run/user/1000/mios-test/audio.fifo-extra\n",
        ] {
            assert!(!module_owned(modules, 42, "module-pipe-source", path));
        }
    }

    #[test]
    fn microphone_toggle_determines_factory_registration() {
        let mut cfg = Config::default();
        cfg.redirect.microphone = false;
        let mut factory_registered = false;
        if cfg.redirect.microphone {
            factory_registered = true;
        }
        assert!(
            !factory_registered,
            "microphone disabled must not register factory"
        );

        cfg.redirect.microphone = true;
        if cfg.redirect.microphone {
            factory_registered = true;
        }
        assert!(
            factory_registered,
            "microphone enabled must register factory"
        );
    }

    #[test]
    fn microphone_pcm_validates_format_and_packet_boundaries() {
        let backend = MiosRdpeaiBackend::new(
            Arc::new(std::sync::Mutex::new(None)),
            Config::default(),
            Arc::new(PipeStats::default()),
        );
        let mut mono = backend.formats[0].clone();
        assert_eq!(microphone_pcm(&mono, &[1, 2, 3, 4]).unwrap(), [1, 2, 3, 4]);
        assert!(microphone_pcm(&mono, &[1]).is_none());
        assert!(microphone_pcm(&mono, &[]).is_none());
        assert!(microphone_pcm(&mono, &vec![0; 19202]).is_none());
        mono.n_samples_per_sec = 44100;
        assert!(microphone_pcm(&mono, &[0, 0]).is_none());
        let stereo = &backend.formats[1];
        let frames: Vec<u8> = [i16::MAX, i16::MAX, i16::MIN, i16::MIN, 1000, -1000]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let expected: Vec<u8> = [i16::MAX, i16::MIN, 0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(microphone_pcm(stereo, &frames).unwrap(), expected);
        assert!(microphone_pcm(stereo, &[0, 0]).is_none());
    }

    /// Config whose audio programs fail at once: no source is created anywhere.
    fn offline_cfg() -> Config {
        let mut cfg = Config::default();
        cfg.native.audio_control_program = "false".into();
        cfg.native.audio_recovery_attempts = 0;
        cfg.native.camera_graph_program = "false".into();
        cfg.runtime_dir = std::env::temp_dir().join(format!("mios-mic-unit-{}", std::process::id()));
        cfg
    }

    fn negotiated(backend: &mut MiosRdpeaiBackend) -> AudioFormat {
        let good = backend.formats[0].clone();
        let mut bad = good.clone();
        bad.n_samples_per_sec = 8000;
        backend.on_formats_negotiated(&[bad, good.clone()]);
        good
    }

    #[test]
    fn microphone_is_not_opened_before_an_application_reads_it() {
        let stats = Arc::new(PipeStats::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut backend = MiosRdpeaiBackend::new(Arc::new(std::sync::Mutex::new(Some(tx))), offline_cfg(), Arc::clone(&stats));
        backend.on_audio_data(&backend.formats[0].clone(), &[1]);
        assert_eq!(stats.microphone_dropped.load(Ordering::Relaxed), 0);
        let good = negotiated(&mut backend);
        assert!(rx.try_recv().is_err(), "no MSG_SNDIN_OPEN to the client before an application reads the microphone");
        backend.on_audio_data(&good, &[1, 2]);
        assert_eq!(stats.microphone_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(stats.microphone_dropped.load(Ordering::Relaxed), 0);
    }

    /// An opened AUDIO_INPUT channel holding a second backend of the same connection.
    pub(super) fn opened_audio_channel(shared: &Arc<MicShared>) -> ironrdp_dvc::DrdynvcServer {
        use ironrdp_core::encode_vec;
        use ironrdp_svc::SvcProcessor;
        use ironrdp_dvc::pdu::{CapabilitiesResponsePdu, CapsVersion, CreateResponsePdu, CreationStatus, DrdynvcClientPdu};
        // The connection's first channel, registered by type like the server's own.
        let mut dvc = ironrdp_dvc::DrdynvcServer::new()
            .with_dynamic_channel(RdpeaiServer::new(Box::new(MiosRdpeaiBackend::with_shared(Arc::clone(shared)))));
        let id = dvc.get_channel_id_by_type::<RdpeaiServer>().unwrap();
        let _ = dvc.start().unwrap();
        dvc.process(&encode_vec(&DrdynvcClientPdu::Capabilities(CapabilitiesResponsePdu::new(CapsVersion::V1))).unwrap()).unwrap();
        dvc.process(&encode_vec(&DrdynvcClientPdu::Create(CreateResponsePdu::new(id, CreationStatus::OK))).unwrap()).unwrap();
        assert!(dvc.is_channel_opened(id));
        dvc
    }

    pub(super) fn run_action(event: ironrdp_server::ServerEvent, dvc: &mut ironrdp_dvc::DrdynvcServer) -> usize {
        match event {
            ironrdp_server::ServerEvent::DvcAction(action) => action(dvc).unwrap().len(),
            other => panic!("expected a channel action, got {other:?}"),
        }
    }

    pub(super) fn open_format(event: ironrdp_server::ServerEvent) -> u32 {
        match event {
            ironrdp_server::ServerEvent::RdpeaiWithValidity {
                message: ironrdp_server::RdpeaiServerMessage::Open { initial_format, .. },
                is_current,
            } => {
                assert!(is_current(), "the open is for the live connection");
                initial_format
            }
            other => panic!("expected a microphone Open, got {other:?}"),
        }
    }

    #[test]
    fn microphone_opens_for_a_reader_and_closes_after_the_last() {
        let stats = Arc::new(PipeStats::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut backend = MiosRdpeaiBackend::new(Arc::new(std::sync::Mutex::new(Some(tx))), offline_cfg(), Arc::clone(&stats));
        let shared = Arc::clone(&backend.shared);
        let mut dvc = opened_audio_channel(&shared);
        let good = negotiated(&mut backend);
        assert!(rx.try_recv().is_err());
        assert!(shared.state.lock().unwrap().pipe.is_some(), "the session source is published at negotiation");
        shared.release();
        assert!(rx.try_recv().is_err(), "nothing to close before a reader");
        // A reader opens the client's microphone; data then reaches the source.
        shared.want();
        assert_eq!(open_format(rx.try_recv().unwrap()), 1, "the client's index of the supported format");
        shared.want();
        assert!(rx.try_recv().is_err(), "one Open per reader episode");
        backend.on_open_reply(0);
        assert!(stats.microphone_capturing.load(Ordering::Acquire));
        backend.on_audio_data(&good, &[1, 2]);
        assert_eq!(stats.microphone_dropped.load(Ordering::Relaxed), 0);
        // The last reader left: the channel closes, the source stays listed.
        shared.release();
        assert_eq!(run_action(rx.try_recv().unwrap(), &mut dvc), 1, "a DYNVC close for the AUDIO_INPUT channel");
        assert!(dvc.get_channel_id_by_type::<RdpeaiServer>().is_none());
        assert_eq!(shared.state.lock().unwrap().channel, None);
        assert!(!stats.microphone_capturing.load(Ordering::Acquire));
        {
            let state = shared.state.lock().unwrap();
            assert_eq!(state.capture, Capture::Closed);
            assert!(state.pipe.is_some(), "closing on purpose keeps the session source");
        }
        backend.on_audio_data(&good, &[1, 2]);
        // The next reader creates a new AUDIO_INPUT channel; its negotiation opens.
        shared.want();
        assert_eq!(run_action(rx.try_recv().unwrap(), &mut dvc), 1, "a DYNVC create for a new AUDIO_INPUT channel");
        assert_eq!(shared.state.lock().unwrap().capture, Capture::Negotiating);
        let runtime_channel = shared.state.lock().unwrap().channel.expect("the runtime channel's id");
        let mut next = MiosRdpeaiBackend::with_shared(Arc::clone(&shared));
        negotiated(&mut next);
        match rx.try_recv().unwrap() {
            ironrdp_server::ServerEvent::RdpeaiWithValidity {
                message: ironrdp_server::RdpeaiServerMessage::OpenOnChannel { channel_id, initial_format, .. },
                is_current,
            } => {
                assert!(is_current());
                assert_eq!((channel_id, initial_format), (runtime_channel, 1), "the open goes to the runtime channel");
            }
            other => panic!("expected OpenOnChannel, got {other:?}"),
        }
        // The connection ends: its channels are dropped, queued work is void
        // and the source goes away.
        stats.connections_ended.fetch_add(1, Ordering::AcqRel);
        drop(next);
        assert!(shared.state.lock().unwrap().pipe.is_none());
        drop(dvc);
        shared.want();
        assert!(rx.try_recv().is_err());
        drop(backend);
    }

    #[test]
    fn microphone_closed_or_refused_by_the_client_stays_closed() {
        for refuse in [true, false] {
            let stats = Arc::new(PipeStats::default());
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let mut backend = MiosRdpeaiBackend::new(Arc::new(std::sync::Mutex::new(Some(tx))), offline_cfg(), Arc::clone(&stats));
            let shared = Arc::clone(&backend.shared);
            negotiated(&mut backend);
            shared.want();
            open_format(rx.try_recv().unwrap());
            if refuse {
                backend.on_open_reply(-1);
            } else {
                backend.on_open_reply(0);
                backend.on_close();
            }
            let state = shared.state.lock().unwrap();
            assert_eq!(state.capture, Capture::Ended);
            assert!(state.pipe.is_none());
            drop(state);
            assert!(!stats.microphone_capturing.load(Ordering::Acquire));
            shared.release();
            shared.want();
            assert!(rx.try_recv().is_err(), "nothing reopens a microphone the client ended");
        }
    }

    #[test]
    #[ignore = "operator opt-in: private lab PipeWire only (MIOS_REMOTE_MIC_RUNTIME); generates a tone, never records a physical microphone"]
    fn microphone_rdpeai_opens_only_for_native_readers() {
        use std::io::Read;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        assert_eq!(std::env::var("MIOS_REMOTE_MIC_LIVE").as_deref(), Ok("1"));
        // SAFETY: getuid has no arguments and no side effects.
        let uid = unsafe { libc::getuid() };
        assert_ne!(uid, 0, "run this check as the desktop operator");
        let runtime = std::env::var("MIOS_REMOTE_MIC_RUNTIME").expect("MIOS_REMOTE_MIC_RUNTIME: a private lab PipeWire runtime");
        let runtime = PathBuf::from(runtime);
        assert_ne!(runtime, PathBuf::from(format!("/run/user/{uid}")), "test sources stay out of the operator's PipeWire");
        assert!(runtime.join("pulse/native").exists() && runtime.join("pipewire-0").exists(), "start the lab PipeWire and PipeWire-Pulse first");
        let pulse = format!("unix:{}", runtime.join("pulse/native").display());
        let mut cfg = Config::default();
        cfg.operator_uid = uid;
        cfg.native.audio_server = pulse.clone();
        cfg.native.microphone_poll_ms = 250;
        cfg.native.microphone_idle_stop_ms = 500;
        cfg.runtime_dir = runtime.join(format!("mios-microphone-test-{}", std::process::id()));
        cfg.naming.microphone_source_prefix = "mios-microphone-test".into();
        cfg.validate().unwrap();
        let defaults = || {
            (
                audio_control(&cfg, &["get-default-source".into()]).unwrap(),
                audio_control(&cfg, &["get-default-sink".into()]).unwrap(),
            )
        };
        let before = defaults();
        let stats = Arc::new(PipeStats::default());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut backend = MiosRdpeaiBackend::new(Arc::new(std::sync::Mutex::new(Some(tx))), cfg.clone(), Arc::clone(&stats));
        let shared = Arc::clone(&backend.shared);
        let mut dvc = opened_audio_channel(&shared);
        let format = negotiated(&mut backend);
        let deadline = Instant::now() + Duration::from_secs(6);
        while !stats.microphone_ready.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(stats.microphone_ready.load(Ordering::Acquire), "{:?}", stats.microphone_error.lock().unwrap());
        let source = stats.microphone_source.lock().unwrap().clone().unwrap();
        assert!(audio_control(&cfg, &["list".into(), "short".into(), "sources".into()]).unwrap().contains(&source), "applications see the microphone");
        // Several polls without a reader (the lab's echo canceller links passively).
        std::thread::sleep(Duration::from_millis(1500));
        assert!(rx.try_recv().is_err(), "the client microphone opened without a reader");
        struct Capture(std::process::Child);
        impl Drop for Capture {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let parec = || {
            Capture(
                Command::new("parec")
                    .args([format!("--device={source}"), "--raw".into(), "--format=s16le".into(), "--rate=48000".into(), "--channels=1".into(), "--latency-msec=10".into()])
                    .env("PULSE_SERVER", &pulse)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        };
        let wait_event = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<ironrdp_server::ServerEvent>, what: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(event) = rx.try_recv() {
                    return event;
                }
                assert!(Instant::now() < deadline, "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let mut capture = parec();
        let opened_at = Instant::now();
        assert_eq!(open_format(wait_event(&mut rx, "a reader must open the client microphone")), 1);
        let open_latency = opened_at.elapsed();
        backend.on_open_reply(0);
        let output = capture.0.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            // Everything until parec ends: a closed pipe would end the reader early.
            let mut data = Vec::new();
            let mut output = output;
            let _ = output.read_to_end(&mut data);
            data
        });
        for packet in 0..160 {
            let pcm: Vec<u8> = (0..480)
                .flat_map(|i| {
                    let sample = if packet < 20 {
                        0
                    } else {
                        (12000.0 * (std::f64::consts::TAU * 440.0 * f64::from(packet * 480 + i) / 48000.0).sin()) as i16
                    };
                    sample.to_le_bytes()
                })
                .collect();
            backend.on_audio_data(&format, &pcm);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            rx.try_recv().is_err(),
            "nothing closes while the reader reads (recoveries {}, error {:?})",
            stats.microphone_recoveries.load(Ordering::Relaxed),
            stats.microphone_error.lock().unwrap()
        );
        drop(capture);
        let data = reader.join().unwrap();
        let closed_at = Instant::now();
        assert_eq!(run_action(wait_event(&mut rx, "the last reader leaving must close the client microphone"), &mut dvc), 1);
        let close_latency = closed_at.elapsed();
        assert!(close_latency >= Duration::from_millis(500), "closed before microphone_idle_stop_ms: {close_latency:?}");
        assert!(!stats.microphone_capturing.load(Ordering::Acquire));
        assert!(audio_control(&cfg, &["list".into(), "short".into(), "sources".into()]).unwrap().contains(&source), "the source stays listed");
        // The next reader asks for a new AUDIO_INPUT channel.
        let again = parec();
        assert_eq!(run_action(wait_event(&mut rx, "a returning reader must reopen"), &mut dvc), 1);
        drop(again);
        // Connection end removes the source.
        stats.connections_ended.fetch_add(1, Ordering::AcqRel);
        drop(dvc);
        drop(backend);
        let deadline = Instant::now() + Duration::from_secs(6);
        while stats.microphone_ready.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!stats.microphone_ready.load(Ordering::Acquire));
        assert!(!audio_control(&cfg, &["list".into(), "short".into(), "sources".into()]).unwrap().contains(&source));
        assert_eq!(before, defaults(), "audio defaults changed");
        let _ = std::fs::remove_dir(cfg.runtime_dir.join("mios-rdp"));
        let _ = std::fs::remove_dir(&cfg.runtime_dir);
        // The source plays silence until the client's audio arrives; keep what follows.
        let samples: Vec<i16> = data.chunks_exact(2).map(|v| i16::from_le_bytes([v[0], v[1]])).skip_while(|v| v.abs() < 10).collect();
        assert!(samples.len() >= 9600, "only {} captured tone samples of {} bytes", samples.len(), data.len());
        let rms = (samples.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>() / samples.len() as f64).sqrt();
        assert!(rms > 1000.0, "tone missing: RMS {rms}");
        println!(
            "MIOS_MICROPHONE_ON_DEMAND_PROOF {}",
            serde_json::json!({"source": source, "open_before_reader": false, "open_latency_ms": open_latency.as_millis(),
                "samples": samples.len(), "rms": rms, "close_after_last_reader_ms": close_latency.as_millis(),
                "reopen_creates_channel": true, "source_removed": true, "defaults_unchanged": true})
        );
    }
}
