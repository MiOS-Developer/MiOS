// AI-hint: One RDP connection at a time into the live session: accept loop with the source allow-list, dead-client detection, and the life cycle of capture, encoding and input.
//! One RDP connection at a time into the operator's live session: the IronRDP display/connection
//! hooks, the accept loop (source allow-list before a byte is parsed, ConnectionPolicy Reject while a
//! session is live, TCP keepalive + TCP_USER_TIMEOUT so a dead phone is dropped in ~15 s), and the
//! per-session lifecycle (display service attach, capture, encode pipeline, input, stats).

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout;
use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
use ironrdp_server::{
    BitmapUpdate, ConnectionHandler, ConnectionInfo, DesktopSize, DisplayContext, DisplayUpdate, PixelFormat,
    RdpServerDisplay, RdpServerDisplayUpdates, ServerResult,
};
use serde_json::json;
use tracing::{error, info, warn};

use crate::capture::{self, CaptureHandle, CaptureParams, Frame};
use crate::config::Config;
use crate::display::{Applied, DisplayClient};
use crate::input;
use crate::pipeline::{self, Gfx, PipeParams, PipeStats};

pub struct Session {
    pub cfg: Config,
    pub display: Arc<DisplayClient>,
    pub gfx: Arc<Gfx>,
    pub stats: Arc<PipeStats>,
    pub authenticated: Arc<AtomicBool>,
    pub conn_suppressed: Mutex<Option<Arc<AtomicBool>>>,
    pub suppressed: Arc<AtomicBool>,
    pub operator_paused: Arc<AtomicBool>,
    pub desktop: Arc<AtomicU64>,
    pub layout: Arc<AtomicU32>,
    pub capture_hz: Arc<AtomicU32>,
    pub refresh: Arc<AtomicBool>,
    pub input_tx: Mutex<std::sync::mpsc::Sender<input::Cmd>>,
    pub input_counters: Arc<input::InputCounters>,
    pub clip_counters: Arc<crate::clip::ClipCounters>,
    pub capture: Mutex<Option<CaptureHandle>>,
    pub capture_info: Mutex<Option<Arc<Mutex<capture::CaptureInfo>>>>,
    pub capture_stats: Mutex<Option<Arc<capture::CaptureStats>>>,
    pub pipe: Mutex<Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>>,
    pub bitmap: Arc<pipeline::BitmapSlot>,
    pub mailbox: Mutex<Option<Arc<capture::Mailbox>>>,
    pub applied: Mutex<Option<Applied>>,
    pub attached: AtomicBool,
    pub peer: crate::auth::CurrentPeer,
    pub client: Mutex<serde_json::Value>,
    pub connected_at: Mutex<Option<Instant>>,
    pub out_hz: AtomicU32,
    pub user: Arc<Mutex<Option<String>>>,
    pub cookie_handle: Mutex<Option<ironrdp_server::AutoReconnectCookieHandle>>,
    pub disconnect_handle: Mutex<Option<ironrdp_server::ErrorInfoDisconnectHandle>>,
    pub next_cookie: Mutex<Option<ironrdp_server::ServerAutoReconnect>>,
    pub arc_rejected: AtomicBool,
}

impl Session {
    pub fn desktop_size(&self) -> (u32, u32) {
        let v = self.desktop.load(Ordering::Relaxed);
        ((v >> 32) as u32, (v & 0xffff_ffff) as u32)
    }

    fn set_desktop(&self, w: u32, h: u32) {
        self.desktop.store((u64::from(w) << 32) | u64::from(h), Ordering::SeqCst);
    }

    /// New TCP connection (before any byte): fresh per-connection state, nothing authenticated.
    pub fn begin_connection(&self, peer: SocketAddr) {
        self.gfx.reset();
        self.authenticated.store(false, Ordering::SeqCst);
        self.arc_rejected.store(false, Ordering::SeqCst);
        *self.next_cookie.lock().expect("cookie") = None;
        *self.conn_suppressed.lock().expect("sup") = None;
        self.suppressed.store(false, Ordering::SeqCst);
        self.operator_paused.store(false, Ordering::SeqCst);
        *self.peer.lock().expect("peer") = Some(peer.ip());
        *self.connected_at.lock().expect("t") = Some(Instant::now());
        *self.client.lock().expect("client") = json!({"peer": peer.to_string()});
        self.stats.bitmap_write.lock().expect("bitmap write").clear();
        drop(self.bitmap.take_pending()); // never hand a previous connection's pending frame to a new one
    }

    /// Post-authentication: remote output, capture and encode pipeline.
    fn start(&self, w: u32, h: u32) -> Result<Applied> {
        let applied = self.display.attach(w, h).context("display service attach")?;
        info!(output = %applied.output, w = applied.width, h = applied.height, scale = applied.scale, x = applied.x, y = applied.y, "remote output attached");
        self.set_desktop(applied.width, applied.height);
        self.out_hz.store(applied.hz, Ordering::Relaxed);
        *self.applied.lock().expect("applied") = Some(applied.clone());
        self.layout.store(0, Ordering::SeqCst);
        self.capture_hz.store(self.cfg.target_hz, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        let cap = capture::spawn(CaptureParams {
            output: applied.output.clone(),
            paint_cursor: self.cfg.native.cursor != "client",
            max_hz: Arc::clone(&self.capture_hz),
            layout: Arc::clone(&self.layout),
            paused: Arc::clone(&self.suppressed),
            stop: Arc::clone(&stop),
            matrix: crate::gpu::Matrix::parse(&self.cfg.native.color_matrix).expect("validated"),
            modifiers: self.cfg.native.capture_modifiers.clone(),
            path: self.cfg.native.capture_path.clone(),
            convert_threads: self.cfg.native.convert_threads,
            gpu_priority: self.cfg.native.gpu_priority.clone(),
            output_wait: Duration::from_secs(10),
        })
        .inspect_err(|_| drop(self.display.detach()))?;
        *self.mailbox.lock().expect("mb") = Some(Arc::clone(&cap.mailbox));
        *self.capture_info.lock().expect("ci") = Some(Arc::clone(&cap.info));
        *self.capture_stats.lock().expect("cs") = Some(Arc::clone(&cap.stats));
        let pstop = Arc::new(AtomicBool::new(false));
        let jh = pipeline::spawn(
            PipeParams {
                native: self.cfg.native.clone(),
                target_hz: self.cfg.target_hz,
                bitmap: Arc::clone(&self.bitmap),
                layout: Arc::clone(&self.layout),
                capture_hz: Arc::clone(&self.capture_hz),
                authenticated: Arc::clone(&self.authenticated),
                suppressed: Arc::clone(&self.suppressed),
                stop: Arc::clone(&pstop),
                refresh_request: Arc::clone(&self.refresh),
                egfx_wait: Duration::from_millis(self.cfg.native.egfx_wait_ms),
            },
            Arc::clone(&self.gfx),
            Arc::clone(&cap.mailbox),
            Arc::clone(&self.stats),
        );
        *self.capture.lock().expect("cap") = Some(cap);
        *self.pipe.lock().expect("pipe") = Some((pstop, jh));
        self.attached.store(true, Ordering::SeqCst);
        Ok(applied)
    }

    pub fn disconnect(&self, why: ProtocolIndependentCode) {
        if let Some(h) = self.disconnect_handle.lock().expect("dh").as_ref() {
            let _ = h.disconnect(ErrorInfo::ProtocolIndependentCode(why));
        }
    }

    /// Connection over: stop capture/encode, release input, hand the cursor back, linger the output.
    pub fn end_connection(&self, result: &ServerResult<()>) {
        self.stats.bitmap_write.lock().expect("bitmap write").clear();
        let dur = self.connected_at.lock().expect("t").take().map(|t| t.elapsed()).unwrap_or_default();
        let peer = self.peer.lock().expect("peer").map(|p| p.to_string()).unwrap_or_default();
        let was = self.attached.swap(false, Ordering::SeqCst);
        if let Some((stop, jh)) = self.pipe.lock().expect("pipe").take() {
            stop.store(true, Ordering::SeqCst);
            self.gfx.notify();
            if let Some(mb) = self.mailbox.lock().expect("mb").as_ref() {
                mb.notify();
            }
            let _ = jh.join();
        }
        if let Some(mut c) = self.capture.lock().expect("cap").take() {
            c.stop();
        }
        self.mailbox.lock().expect("mb").take();
        let _ = self.input_tx.lock().expect("input").send(input::Cmd::Release);
        self.authenticated.store(false, Ordering::SeqCst);
        if was {
            if let Err(e) = self.display.detach() {
                warn!("display detach: {e:#}");
            }
        }
        match result {
            Ok(()) => info!(%peer, secs = dur.as_secs(), attached = was, "client disconnected"),
            Err(e) => info!(%peer, secs = dur.as_secs(), attached = was, "connection ended: {e:#}"),
        }
        self.gfx.reset();
    }
}

/// RdpServerDisplay over the session (one per server, reused across connections).
pub struct Display {
    pub s: Arc<Session>,
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        let (w, h) = self.s.desktop_size();
        DesktopSize { width: w.max(200) as u16, height: h.max(200) as u16 }
    }

    async fn request_initial_size(&mut self, client: DesktopSize) -> DesktopSize {
        // Called after the credential validator accepted (or a valid auto-reconnect cookie).
        if self.s.arc_rejected.load(Ordering::SeqCst) {
            return self.size().await;
        }
        if self.s.attached.load(Ordering::SeqCst) {
            return self.size().await; // deactivation-reactivation: keep the attached output
        }
        self.s.authenticated.store(true, Ordering::SeqCst);
        let max_w = u32::from(self.s.cfg.native.max_width).max(200);
        let max_h = u32::from(self.s.cfg.native.max_height).max(200);
        let w = u32::from(client.width).clamp(200, max_w) & !1;
        let h = u32::from(client.height).clamp(200, max_h) & !1;
        info!(client_w = client.width, client_h = client.height, w, h, "client desktop size");
        let s = Arc::clone(&self.s);
        let r = tokio::task::spawn_blocking(move || s.start(w, h)).await;
        match r {
            Ok(Ok(a)) => DesktopSize { width: a.width as u16, height: a.height as u16 },
            Ok(Err(e)) => {
                error!("could not start the remote display: {e:#}");
                // A client without a desktop would keep the next one out.
                self.s.disconnect(ProtocolIndependentCode::RpcInitiatedDisconnect);
                self.s.set_desktop(w, h);
                DesktopSize { width: w as u16, height: h as u16 }
            }
            Err(e) => {
                error!("remote display start panicked: {e}");
                DesktopSize { width: w as u16, height: h as u16 }
            }
        }
    }

    async fn updates(&mut self, ctx: DisplayContext) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        self.s.suppressed.store(self.s.operator_paused.load(Ordering::Relaxed) || ctx.display_suppressed.load(Ordering::Relaxed), Ordering::Relaxed);
        *self.s.conn_suppressed.lock().expect("sup") = Some(ctx.display_suppressed);
        Ok(Box::new(Updates {
            bitmap: Arc::clone(&self.s.bitmap),
            hide_pointer: self.s.cfg.native.cursor != "client",
            size: self.s.desktop_size(),
            pending: None,
            reference: None,
            s: Arc::clone(&self.s),
        }))
    }

    fn request_layout(&mut self, layout: DisplayControlMonitorLayout) {
        let Some(m) = layout.monitors().iter().find(|m| m.is_primary()).or_else(|| layout.monitors().first()) else {
            return;
        };
        let (w, h) = m.dimensions();
        let dpi = monitor_dpi(w, h, m.physical_dimensions());
        info!(
            w,
            h,
            orientation = ?m.orientation(),
            physical = ?m.physical_dimensions(),
            desktop_scale = ?m.desktop_scale_factor(),
            device_scale = ?m.device_scale_factor().map(|d| d.value()),
            monitors = layout.monitors().len(),
            "DISP layout from the client"
        );
        if self.s.cfg.mode == "mirror" {
            info!("mode = mirror: client resize refused");
            return;
        }
        let max_w = u32::from(self.s.cfg.native.max_width).max(200);
        let max_h = u32::from(self.s.cfg.native.max_height).max(200);
        let (w, h) = (w.clamp(200, max_w) & !1, h.clamp(200, max_h) & !1);
        let s = Arc::clone(&self.s);
        std::thread::spawn(move || match s.display.layout(w, h, dpi) {
            Ok(a) => {
                info!(w = a.width, h = a.height, scale = a.scale, "remote output resized");
                s.set_desktop(a.width, a.height);
                *s.applied.lock().expect("applied") = Some(a);
            }
            Err(e) => warn!("resize refused: {e:#}"),
        });
    }
}

/// DISP physical dimensions are millimeters, but some mobile clients send pixel-like
/// values instead. An implausible hint forces the bridge to use desktop scale on phones.
/// Treat it as absent so the bridge can retain a prior valid hint or use its sizing policy.
fn monitor_dpi(w: u32, h: u32, physical: Option<(u32, u32)>) -> Option<f64> {
    let (pw, ph) = physical?;
    let density = |mw, mh| {
        let x = f64::from(w) * 25.4 / f64::from(mw);
        let y = f64::from(h) * 25.4 / f64::from(mh);
        ((50.0..=1000.0).contains(&x)
            && (50.0..=1000.0).contains(&y)
            && x.max(y) <= 1.25 * x.min(y))
            .then_some((x + y) * 0.5)
    };
    // Prefer dimensions already aligned with the framebuffer; accept clients reporting
    // their panel dimensions in its natural orientation when only that ordering is sane.
    density(pw, ph).or_else(|| density(ph, pw))
}

#[cfg(test)]
mod monitor_dpi_tests {
    use super::monitor_dpi;

    #[test]
    fn ignores_missing_or_invalid_metrics() {
        assert_eq!(monitor_dpi(1080, 2400, None), None);
        assert_eq!(monitor_dpi(1080, 2400, Some((0, 160))), None);
        assert_eq!(monitor_dpi(1080, 2400, Some((70, 0))), None);
        assert_eq!(monitor_dpi(1080, 2400, Some((40, 350))), None);
    }

    #[test]
    fn ignores_pixel_like_mm_for_both_orientations() {
        assert_eq!(monitor_dpi(1080, 2400, Some((1080, 2400))), None);
        assert_eq!(monitor_dpi(2400, 1080, Some((1080, 2400))), None);
        assert_eq!(monitor_dpi(1080, 2400, Some((2400, 1080))), None);
    }

    #[test]
    fn realistic_phone_dpi_survives_rotation_and_panel_dimension_order() {
        let portrait = monitor_dpi(1080, 2400, Some((70, 155))).unwrap();
        let landscape = monitor_dpi(2400, 1080, Some((155, 70))).unwrap();
        let native_panel_order = monitor_dpi(2400, 1080, Some((70, 155))).unwrap();
        assert!((390.0..400.0).contains(&portrait));
        assert_eq!(portrait, landscape);
        assert_eq!(portrait, native_panel_order);
    }

    #[test]
    fn preserves_ordinary_desktop_dpi() {
        let dpi = monitor_dpi(1920, 1080, Some((531, 299))).unwrap();
        assert!((91.0..93.0).contains(&dpi));
    }
}

struct Updates {
    bitmap: Arc<pipeline::BitmapSlot>,
    hide_pointer: bool,
    size: (u32, u32),
    pending: Option<Frame>,
    reference: Option<(u32,u32,u32,bytes::Bytes)>,
    s: Arc<Session>,
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        // IronRDP's serial display loop has completed the preceding bitmap's
        // encoder and writes before entering here. This is socket completion,
        // not a client-render acknowledgement (the bitmap protocol has none).
        let completed = self.s.stats.bitmap_write.lock().expect("bitmap write").complete(Instant::now());
        if let Some((service,total)) = completed {
            self.s.stats.bitmap_delivered.fetch_add(1,Ordering::Relaxed);
            let mut samples=self.s.stats.samples.lock().expect("samples");
            samples.bitmap_write_us.push(service);samples.bitmap_capture_to_write_us.push(total);
        }
        if self.s.arc_rejected.load(Ordering::SeqCst) {
            return Ok(None);
        }
        if self.hide_pointer {
            // the pointer is composited into the frames (scaled Hyprland outputs cannot export it)
            self.hide_pointer = false;
            return Ok(Some(DisplayUpdate::HidePointer));
        }
        loop {
        let mut f = match self.pending.take() {
            Some(f) => f,
            None => {
                let f = self.bitmap.take().await;
                let taken = Instant::now();
                let st = &self.s.stats;
                let mut smp = st.samples.lock().expect("samples");
                smp.convert_us.push(f.convert_us);
                smp.capture_to_send_us.push(taken.duration_since(f.ready_at).as_micros() as u64);
                drop(smp);
                f
            }
        };
        if (f.width, f.height) != self.size {
            self.size = (f.width, f.height);
            self.pending = Some(f);
            return Ok(Some(DisplayUpdate::Resize(DesktopSize { width: self.size.0 as u16, height: self.size.1 as u16 })));
        }
        if let Some((w,h,stride,reference))=&self.reference {
            if (*w,*h,*stride)==(f.width,f.height,f.stride) &&
                !pipeline::stabilize_bitmap(&mut f.data,reference,f.width as usize,f.height as usize,f.stride as usize,self.s.cfg.native.bitmap_damage_threshold) {
                self.s.stats.skipped_static.fetch_add(1,Ordering::Relaxed);
                continue;
            }
        }
        let (w, h, stride) = (f.width, f.height, f.stride);
        let ready_at=f.ready_at;
        let data=bytes::Bytes::from(f.data);
        self.reference=Some((w,h,stride,data.clone()));
        let upd = BitmapUpdate {
            x: 0,
            y: 0,
            width: std::num::NonZeroU16::new(w as u16).expect("w"),
            height: std::num::NonZeroU16::new(h as u16).expect("h"),
            format: PixelFormat::BgrA32,
            data,
            stride: std::num::NonZeroUsize::new(stride as usize).expect("stride"),
        };
        let _ = &self.s;
        self.s.stats.bitmap_write.lock().expect("bitmap write").begin(ready_at,Instant::now());
        return Ok(Some(DisplayUpdate::Bitmap(upd)));
        }
    }
}

pub struct Hooks {
    pub s: Arc<Session>,
}

impl ConnectionHandler for Hooks {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        let user = self.s.user.lock().expect("user").clone();
        if info.auto_reconnect && self.s.cfg.auth == "priv" {
            let authorized = user.as_deref().is_some_and(|u| crate::auth::check_user_authorized(u, "mios-rdp"));
            if !authorized {
                warn!(user = ?user, "Auto-reconnect user authorization rejected");
                self.s.arc_rejected.store(true, Ordering::SeqCst);
                self.s.authenticated.store(false, Ordering::SeqCst);
                let inv = crate::random_cookie();
                *self.s.next_cookie.lock().expect("cookie") = Some(inv.clone());
                if let Some(ref ch) = *self.s.cookie_handle.lock().expect("ch") {
                    let _ = ch.set(Some(inv));
                }
                if let Some(ref dh) = *self.s.disconnect_handle.lock().expect("dh") {
                    let _ = dh.disconnect(ErrorInfo::ProtocolIndependentCode(ProtocolIndependentCode::ServerDeniedConnection));
                }
                return;
            }
        }
        if self.s.cfg.native.auto_reconnect {
            let fresh = crate::random_cookie();
            *self.s.next_cookie.lock().expect("cookie") = Some(fresh.clone());
            if let Some(ref ch) = *self.s.cookie_handle.lock().expect("ch") {
                let _ = ch.set(Some(fresh));
            }
        }
        self.s.authenticated.store(true, Ordering::SeqCst);
        self.s.stats.connection_serial.fetch_add(1, Ordering::AcqRel);
        info!(
            keyboard_layout = format!("{:#x}", info.keyboard_layout),
            keyboard_type = ?info.keyboard_type,
            auto_reconnect = info.auto_reconnect,
            user = ?user,
            "session established"
        );
        let mut c = self.s.client.lock().expect("client");
        c["keyboard_layout"] = json!(format!("{:#x}", info.keyboard_layout));
        c["auto_reconnect"] = json!(info.auto_reconnect);
        c["user"] = json!(user);
    }
}

/// Count successful writes below the TLS/RDP layers. This covers legacy bitmap
/// compression too; the encoder payload counter covers only the EGFX paths.
/// Pending writes, errors, flushes and incoming bytes must never add traffic.
pub struct WireStream<T> {
    inner: T,
    stats: Arc<PipeStats>,
}

impl<T> WireStream<T> {
    pub fn new(inner: T, stats: Arc<PipeStats>) -> Self { Self { inner, stats } }
}

impl<T: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for WireStream<T> {
    fn poll_read(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<T: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for WireStream<T> {
    fn poll_write(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, data: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        let this=self.get_mut();
        let result=std::pin::Pin::new(&mut this.inner).poll_write(cx,data);
        if let std::task::Poll::Ready(Ok(n))=&result { this.stats.wire_bytes.fetch_add(*n as u64,Ordering::Relaxed); }
        result
    }
    fn poll_write_vectored(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, data: &[std::io::IoSlice<'_>]) -> std::task::Poll<std::io::Result<usize>> {
        let this=self.get_mut();
        let result=std::pin::Pin::new(&mut this.inner).poll_write_vectored(cx,data);
        if let std::task::Poll::Ready(Ok(n))=&result { this.stats.wire_bytes.fetch_add(*n as u64,Ordering::Relaxed); }
        result
    }
    fn is_write_vectored(&self) -> bool { self.inner.is_write_vectored() }
    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// RDP-only bounded TCP queue, keepalive and dead-peer timeout. Zero buffer
/// settings preserve kernel defaults; no host-wide networking values change.
pub fn tune_socket(s: &tokio::net::TcpStream, cfg: &crate::config::Native) {
    use std::os::fd::AsRawFd as _;
    let fd = s.as_raw_fd();
    let set = |level: i32, opt: i32, v: i32| {
        // SAFETY: integer socket option on a live TCP socket.
        #[allow(unsafe_code)]
        let rc = unsafe {
            libc::setsockopt(fd, level, opt, (&raw const v).cast(), size_of::<i32>() as u32)
        };
        if rc != 0 {
            warn!(level, opt, value=v, error=%std::io::Error::last_os_error(), "RDP TCP socket option failed");
        }
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, cfg.keepalive_seconds.clamp(1, i32::MAX as u64) as i32);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 2);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3);
    set(libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, 10_000);
    if cfg.tcp_send_buffer_kib > 0 { set(libc::SOL_SOCKET, libc::SO_SNDBUF, (cfg.tcp_send_buffer_kib * 1024) as i32); }
    if cfg.tcp_notsent_lowat_kib > 0 { set(libc::IPPROTO_TCP, libc::TCP_NOTSENT_LOWAT, (cfg.tcp_notsent_lowat_kib * 1024) as i32); }
    if let Err(error) = s.set_nodelay(true) { warn!(%error, "RDP TCP_NODELAY failed"); }
}

#[cfg(test)]
mod socket_tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[tokio::test(flavor="current_thread")]
    async fn wire_bytes_match_actual_short_and_vectored_writes_not_reads() {
        use tokio::io::{AsyncReadExt,AsyncWriteExt};
        let (a,mut b)=tokio::io::duplex(8);
        let stats=Arc::new(PipeStats::default());
        let mut counted=WireStream::new(a,Arc::clone(&stats));
        let peer=tokio::spawn(async move {
            let mut received=Vec::new(); b.read_to_end(&mut received).await.unwrap();
            b.write_all(b"reply").await.unwrap(); b.shutdown().await.unwrap(); received
        });
        let payload=vec![91u8;4096];
        counted.write_all(&payload).await.unwrap();
        let n=counted.write_vectored(&[std::io::IoSlice::new(b"abc"),std::io::IoSlice::new(b"defgh")]).await.unwrap();
        assert!(n>0 && n<=8);
        counted.flush().await.unwrap();counted.shutdown().await.unwrap();
        let mut reply=Vec::new(); counted.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply,b"reply");
        let received=peer.await.unwrap();
        assert_eq!(&received[..4096],&payload);
        assert_eq!(&received[4096..],&b"abcdefgh"[..n]);
        assert_eq!(stats.wire_bytes.load(Ordering::SeqCst),received.len() as u64);
        assert_eq!(stats.bytes.load(Ordering::SeqCst),0,"transport bytes must not fabricate encoded payload");
    }

    #[tokio::test(flavor="current_thread")]
    async fn wire_bytes_exclude_pending_and_failed_write_attempts() {
        use std::{pin::Pin,task::{Context,Poll}};
        use tokio::io::{AsyncWrite,AsyncWriteExt};
        struct ShortThenFail { pending:bool,left:usize }
        impl AsyncWrite for ShortThenFail {
            fn poll_write(mut self:Pin<&mut Self>,cx:&mut Context<'_>,data:&[u8])->Poll<std::io::Result<usize>> {
                if self.pending {self.pending=false;cx.waker().wake_by_ref();return Poll::Pending;}
                if self.left==0 {return Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));}
                let n=self.left.min(data.len());self.left-=n;Poll::Ready(Ok(n))
            }
            fn poll_flush(self:Pin<&mut Self>,_:&mut Context<'_>)->Poll<std::io::Result<()>> {Poll::Ready(Ok(()))}
            fn poll_shutdown(self:Pin<&mut Self>,_:&mut Context<'_>)->Poll<std::io::Result<()>> {Poll::Ready(Ok(()))}
        }
        let stats=Arc::new(PipeStats::default());
        let mut stream=WireStream::new(ShortThenFail {pending:true,left:3},Arc::clone(&stats));
        assert_eq!(stream.write_all(&[7;32]).await.unwrap_err().kind(),std::io::ErrorKind::BrokenPipe);
        stream.flush().await.unwrap();stream.shutdown().await.unwrap();
        assert_eq!(stats.wire_bytes.load(Ordering::SeqCst),3,"count accepted bytes once, even when write_all later fails");
    }

    fn option(s: &tokio::net::TcpStream, level: i32, opt: i32) -> i32 {
        let mut value: i32 = 0;
        let mut len = size_of::<i32>() as libc::socklen_t;
        // SAFETY: valid socket and writable integer buffer of exactly len bytes.
        #[allow(unsafe_code)]
        let rc = unsafe { libc::getsockopt(s.as_raw_fd(), level, opt, (&raw mut value).cast(), &raw mut len) };
        assert_eq!(rc, 0);
        value
    }

    #[tokio::test(flavor="current_thread")]
    async fn queue_bounds_apply_only_when_enabled() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socket = tokio::net::TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (_peer, _) = listener.accept().await.unwrap();
        let original = option(&socket, libc::SOL_SOCKET, libc::SO_SNDBUF);
        let mut cfg = crate::config::Native::default();
        cfg.tcp_send_buffer_kib=0; cfg.tcp_notsent_lowat_kib=0;
        tune_socket(&socket, &cfg);
        assert_eq!(option(&socket, libc::SOL_SOCKET, libc::SO_SNDBUF),original);
        assert_eq!(option(&socket, libc::IPPROTO_TCP, libc::TCP_NOTSENT_LOWAT),0);
        cfg.tcp_send_buffer_kib=128; cfg.tcp_notsent_lowat_kib=16;
        tune_socket(&socket, &cfg);
        // Linux doubles SO_SNDBUF for bookkeeping.
        assert_eq!(option(&socket, libc::SOL_SOCKET, libc::SO_SNDBUF),256*1024);
        assert_eq!(option(&socket, libc::IPPROTO_TCP, libc::TCP_NOTSENT_LOWAT),16*1024);
        assert!(socket.nodelay().unwrap());
    }
}

pub fn peer_ok(cfg: &Config, ip: IpAddr) -> bool {
    cfg.peer_allowed(ip)
}
