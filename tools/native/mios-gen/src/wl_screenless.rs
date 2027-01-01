// AI-hint: The parent of a MiOS desktop that has no screen (`mios-gen nested-session --target headless`): a Wayland server
// for exactly one kind of client, the session's own Hyprland. Aquamarine needs a parent that announces a render node
// (linux-dmabuf) and paces its frames; its headless backend alone has no allocator, and a real parent compositor would
// draw every frame a second time. This one draws nothing, opens no display, owns no input device and gives none: it
// answers the registry, hands every buffer straight back and times the frame callbacks. The desktop's own display is a
// headless output of that Hyprland; the window shown here only carries the first frames.
// AI-related: tools/native/mios-gen/src/nested_session.rs, tools/native/mios-gen/src/wl_device_proxy.rs (wire helpers),
//   usr/share/mios/mios.toml [desktop.nested.targets.headless], usr/share/doc/mios/remote-desktop.md
// AI-functions: Screenless, serve, Client
#![cfg(unix)]

use crate::wl_device_proxy::{array_arg, message, recv, send, split, string_at, u32_at};
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Write},
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

/// The globals the session's compositor binds (aquamarine's Wayland backend asks for exactly these versions).
const GLOBALS: [(&str, u32); 5] = [
    ("wl_compositor", 6),
    ("wl_shm", 1),
    ("wl_seat", 9),
    ("xdg_wm_base", 6),
    ("zwp_linux_dmabuf_v1", 4),
];

const fn fourcc(c: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*c)
}
/// Nobody imports these buffers, so the driver's own layout (DRM_FORMAT_MOD_INVALID) is always right; LINEAR is
/// there for drivers without implicit layouts.
const FORMATS: [u32; 8] = [
    fourcc(b"XR24"),
    fourcc(b"AR24"),
    fourcc(b"XB24"),
    fourcc(b"AB24"),
    fourcc(b"XR30"),
    fourcc(b"AR30"),
    fourcc(b"XB30"),
    fourcc(b"AB30"),
];
const MODIFIERS: [u64; 2] = [0x00ff_ffff_ffff_ffff, 0];

pub struct Screenless {
    /// st_rdev of the render node the session's compositor opens.
    pub rdev: u64,
    /// Size of the window the session's compositor opens.
    pub size: (u32, u32),
}
const FRAME: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Registry,
    Compositor,
    Surface,
    Shm,
    Pool,
    Seat,
    Pointer,
    Wm,
    XdgSurface,
    Dmabuf,
    Params,
    /// Objects whose only request of interest is the destructor with this opcode.
    Plain(u16),
}

#[derive(Default)]
struct Surface {
    attached: Option<u32>,
    callbacks: Vec<u32>,
    /// (xdg_surface, xdg_toplevel) and whether the first configure went out.
    toplevel: Option<(u32, u32)>,
    configured: bool,
}

#[derive(Default)]
struct Client {
    kinds: HashMap<u32, Kind>,
    surfaces: HashMap<u32, Surface>,
    /// xdg_surface -> wl_surface
    roles: HashMap<u32, u32>,
    /// Frame callbacks of committed surfaces, answered at the next tick.
    due: Vec<u32>,
    serial: u32,
    out: Vec<u8>,
    out_fds: Vec<OwnedFd>,
}

fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_ne_bytes()).collect()
}

fn text(s: &str) -> Vec<u8> {
    let mut b = (s.len() as u32 + 1).to_ne_bytes().to_vec();
    b.extend_from_slice(s.as_bytes());
    b.resize(4 + ((s.len() + 4) & !3), 0);
    b
}

fn format_table() -> io::Result<(OwnedFd, u32)> {
    let mut table = Vec::new();
    for modifier in MODIFIERS {
        for format in FORMATS {
            table.extend_from_slice(&words(&[format, 0]));
            table.extend_from_slice(&modifier.to_ne_bytes());
        }
    }
    let memfd =
        rustix::fs::memfd_create("mios-screenless-formats", rustix::fs::MemfdFlags::CLOEXEC)?;
    let mut file = std::fs::File::from(memfd);
    file.write_all(&table)?;
    Ok((OwnedFd::from(file), table.len() as u32))
}

impl Client {
    fn event(&mut self, id: u32, op: u16, args: &[u8]) {
        self.out.extend_from_slice(&message(id, op, args));
    }
    /// An object ended: the client may use its number again.
    fn gone(&mut self, id: u32) {
        self.kinds.remove(&id);
        self.event(1, 1, &words(&[id]));
    }
    fn add(&mut self, id: Option<u32>, kind: Kind) {
        if let Some(id) = id {
            self.kinds.insert(id, kind);
        }
    }

    fn configure(&mut self, surface: u32, size: (u32, u32)) {
        let Some(s) = self.surfaces.get_mut(&surface) else {
            return;
        };
        let Some((xdg, top)) = s.toplevel else { return };
        s.configured = true;
        self.serial += 1;
        let serial = self.serial;
        let mut a = words(&[size.0, size.1]);
        a.extend(array_arg(&[]));
        self.event(top, 0, &a);
        self.event(xdg, 0, &words(&[serial]));
    }

    fn feedback(&mut self, id: u32, rdev: u64) -> io::Result<()> {
        let (fd, size) = format_table()?;
        self.out_fds.push(fd);
        self.event(id, 1, &words(&[size]));
        let device = array_arg(&rdev.to_ne_bytes());
        self.event(id, 2, &device);
        self.event(id, 4, &device);
        let all: Vec<u8> = (0..size as u16 / 16).flat_map(u16::to_ne_bytes).collect();
        self.event(id, 5, &array_arg(&all));
        self.event(id, 6, &words(&[0]));
        self.event(id, 3, &[]);
        self.event(id, 0, &[]);
        Ok(())
    }

    fn request(&mut self, id: u32, op: u16, args: &[u8], s: &Screenless) -> io::Result<()> {
        let new = u32_at(args, 0);
        if id == 1 {
            match (op, new) {
                (0, Some(cb)) => {
                    let serial = self.serial;
                    self.event(cb, 0, &words(&[serial]));
                    self.gone(cb);
                }
                (1, Some(registry)) => {
                    self.kinds.insert(registry, Kind::Registry);
                    for (i, (name, version)) in GLOBALS.iter().enumerate() {
                        let mut a = words(&[i as u32 + 1]);
                        a.extend(text(name));
                        a.extend(words(&[*version]));
                        self.event(registry, 0, &a);
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        let Some(kind) = self.kinds.get(&id).copied() else {
            return Ok(());
        };
        match (kind, op) {
            (Kind::Registry, 0) => {
                let Some((name, o)) = string_at(args, 4) else {
                    return Ok(());
                };
                let Some(object) = u32_at(args, o + 4) else {
                    return Ok(());
                };
                let kind = match name {
                    "wl_compositor" => Kind::Compositor,
                    "wl_shm" => Kind::Shm,
                    "wl_seat" => Kind::Seat,
                    "xdg_wm_base" => Kind::Wm,
                    "zwp_linux_dmabuf_v1" => Kind::Dmabuf,
                    _ => return Ok(()),
                };
                self.kinds.insert(object, kind);
                match kind {
                    Kind::Shm => {
                        self.event(object, 0, &words(&[0]));
                        self.event(object, 0, &words(&[1]));
                    }
                    // No pointer, no keyboard: what controls this desktop arrives in the session itself.
                    Kind::Seat => self.event(object, 0, &words(&[0])),
                    _ => {}
                }
            }
            (Kind::Compositor, 0) => {
                self.add(new, Kind::Surface);
                if let Some(n) = new {
                    self.surfaces.insert(n, Surface::default());
                }
            }
            (Kind::Compositor, 1) => self.add(new, Kind::Plain(0)),
            (Kind::Surface, 0) => {
                self.surfaces.remove(&id);
                self.gone(id);
            }
            (Kind::Surface, 1) => {
                if let Some(x) = self.surfaces.get_mut(&id) {
                    x.attached = new.filter(|b| *b != 0);
                }
            }
            (Kind::Surface, 3) => {
                if let (Some(x), Some(cb)) = (self.surfaces.get_mut(&id), new) {
                    x.callbacks.push(cb);
                }
            }
            (Kind::Surface, 6) => {
                let Some(x) = self.surfaces.get_mut(&id) else {
                    return Ok(());
                };
                let (buffer, first) = (x.attached.take(), !x.configured && x.toplevel.is_some());
                self.due.append(&mut x.callbacks);
                if let Some(b) = buffer {
                    self.event(b, 0, &[]);
                }
                if first {
                    self.configure(id, s.size);
                }
            }
            (Kind::Shm, 0) => self.add(new, Kind::Pool),
            (Kind::Pool, 0) => self.add(new, Kind::Plain(0)),
            (Kind::Pool, 1) => self.gone(id),
            (Kind::Seat, 0 | 1) => self.add(new, Kind::Pointer),
            (Kind::Seat, 2) => self.add(new, Kind::Plain(0)),
            (Kind::Seat, 3) => self.gone(id),
            // wl_pointer.release is request 1, wl_keyboard.release request 0; set_cursor carries arguments.
            (Kind::Pointer, _) if args.is_empty() => self.gone(id),
            (Kind::Wm, 1) => self.add(new, Kind::Plain(0)),
            (Kind::Wm, 2) => {
                self.add(new, Kind::XdgSurface);
                if let (Some(x), Some(surface)) = (new, u32_at(args, 4)) {
                    self.roles.insert(x, surface);
                }
            }
            (Kind::XdgSurface, 0) => {
                self.roles.remove(&id);
                self.gone(id);
            }
            (Kind::XdgSurface, 1) => {
                self.add(new, Kind::Plain(0));
                if let (Some(top), Some(surface)) = (new, self.roles.get(&id).copied()) {
                    if let Some(x) = self.surfaces.get_mut(&surface) {
                        x.toplevel = Some((id, top));
                    }
                }
            }
            (Kind::Dmabuf, 1) => self.add(new, Kind::Params),
            (Kind::Dmabuf, 2 | 3) => {
                self.add(new, Kind::Plain(0));
                if let Some(n) = new {
                    self.feedback(n, s.rdev)?;
                }
            }
            (Kind::Params, 3) => self.add(new, Kind::Plain(0)),
            (Kind::Wm | Kind::Dmabuf | Kind::Params, 0) => self.gone(id),
            (Kind::Plain(destroy), op) if op == destroy => self.gone(id),
            _ => {}
        }
        Ok(())
    }

    fn tick(&mut self, started: Instant) {
        let ms = started.elapsed().as_millis() as u32;
        for cb in std::mem::take(&mut self.due) {
            self.event(cb, 0, &words(&[ms]));
            self.gone(cb);
        }
    }
}

fn client(sock: UnixStream, s: &Screenless) -> Result<(), String> {
    let started = Instant::now();
    let mut c = Client::default();
    let mut buf = vec![0u8; 1 << 16];
    let mut pending = Vec::new();
    let mut last = Instant::now();
    loop {
        if !c.out.is_empty() {
            let fds = std::mem::take(&mut c.out_fds);
            send(&sock, &c.out, fds).map_err(|e| e.to_string())?;
            c.out.clear();
        }
        let wait = if c.due.is_empty() {
            None
        } else {
            let left = (last + FRAME).saturating_duration_since(Instant::now());
            if left < Duration::from_micros(100) {
                last = Instant::now();
                c.tick(started);
                continue;
            }
            Some(left)
        };
        sock.set_read_timeout(wait).map_err(|e| e.to_string())?;
        // Fds of buffers and cursor images arrive here; this server reads none of them, so they close at once.
        let n = match recv(&sock, &mut buf, &mut VecDeque::new()) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(e) => return Err(e.to_string()),
        };
        pending.extend_from_slice(&buf[..n]);
        let (msgs, used) = split(&pending)?;
        for (id, op, r) in msgs {
            c.request(id, op, &pending[r], s)
                .map_err(|e| e.to_string())?;
        }
        pending.drain(..used);
    }
}

/// Serve the session's compositor on `listener`.
pub fn serve(listener: UnixListener, s: Arc<Screenless>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(sock) = conn else { break };
            let s = s.clone();
            thread::spawn(move || {
                if let Err(e) = client(sock, &s) {
                    eprintln!("mios-gen screenless parent: {e}");
                }
            });
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_until(
        sock: &UnixStream,
        got: &mut Vec<u8>,
        want: impl Fn(&[(u32, u16, Vec<u8>)]) -> bool,
    ) -> Vec<(u32, u16, Vec<u8>)> {
        let mut buf = vec![0u8; 65536];
        let mut fds = VecDeque::new();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        loop {
            let (m, _) = split(got).unwrap();
            let all: Vec<_> = m
                .into_iter()
                .map(|(i, o, r)| (i, o, got[r].to_vec()))
                .collect();
            if want(&all) {
                return all;
            }
            let n = recv(sock, &mut buf, &mut fds).unwrap();
            assert!(n > 0, "the server closed the connection: {all:?}");
            got.extend_from_slice(&buf[..n]);
        }
    }

    /// What aquamarine's Wayland backend does, in its order: bind, learn the render node, get a size, show frames.
    #[test]
    fn a_compositor_gets_a_render_node_a_size_and_paced_frames_but_no_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wl");
        let s = Arc::new(Screenless {
            rdev: 0xe280,
            size: (1600, 900),
        });
        serve(UnixListener::bind(&path).unwrap(), s.clone());
        let sock = UnixStream::connect(&path).unwrap();
        let mut req = message(1, 1, &words(&[2]));
        req.extend(message(1, 0, &words(&[3])));
        send(&sock, &req, vec![]).unwrap();
        let mut got = Vec::new();
        let m = read_until(&sock, &mut got, |m| m.iter().any(|x| x.0 == 3));
        let names: HashMap<String, u32> = m
            .iter()
            .filter(|x| x.0 == 2)
            .map(|x| {
                (
                    string_at(&x.2, 4).unwrap().0.to_owned(),
                    u32_at(&x.2, 0).unwrap(),
                )
            })
            .collect();
        assert_eq!(names.len(), GLOBALS.len());
        let bind = |name: &str, version: u32, id: u32| {
            let mut a = words(&[names[name]]);
            a.extend(text(name));
            a.extend(words(&[version, id]));
            message(2, 0, &a)
        };
        got.clear();
        let mut req = bind("wl_compositor", 6, 3);
        req.extend(bind("wl_seat", 9, 4));
        req.extend(bind("xdg_wm_base", 6, 5));
        req.extend(bind("zwp_linux_dmabuf_v1", 4, 6));
        req.extend(message(6, 2, &words(&[7]))); // get_default_feedback
        req.extend(message(3, 0, &words(&[8]))); // create_surface
        req.extend(message(5, 2, &words(&[9, 8]))); // get_xdg_surface
        req.extend(message(9, 1, &words(&[10]))); // get_toplevel
        req.extend(message(8, 6, &[])); // the first commit asks for a size
        send(&sock, &req, vec![]).unwrap();
        let m = read_until(&sock, &mut got, |m| m.iter().any(|x| x.0 == 9));
        let find = |id, op| m.iter().find(|x| x.0 == id && x.1 == op).unwrap();
        assert_eq!(find(4, 0).2, words(&[0]), "the seat has no device");
        assert_eq!(find(7, 2).2, array_arg(&0xe280u64.to_ne_bytes()));
        assert_eq!(&find(10, 0).2[..8], &words(&[1600, 900])[..]);
        // Two frames: every buffer comes straight back, the callbacks keep to the pace.
        got.clear();
        let t = Instant::now();
        for i in 0..2u32 {
            let cb = 20 + i;
            let mut req = message(8, 1, &words(&[50 + i, 0, 0]));
            req.extend(message(8, 3, &words(&[cb])));
            req.extend(message(8, 6, &[]));
            send(&sock, &req, vec![]).unwrap();
            let m = read_until(&sock, &mut got, |m| {
                m.iter().any(|x| x.0 == cb) && m.iter().any(|x| x.0 == 1 && x.2 == words(&[cb]))
            });
            assert!(m.iter().any(|x| x.0 == 50 + i && x.1 == 0), "{m:?}");
        }
        assert!(
            t.elapsed() >= Duration::from_millis(16),
            "{:?}",
            t.elapsed()
        );
    }
}
