// AI-hint: Reports which window of the active desktop holds a focused editable field, from accessibility metadata, for clients without a text-input protocol.
// AI-related: usr/share/mios/quickshell/OskBridge.qml, src/mios-rs/mios-tests/src/hyprland_and_3d/live/osk.rs
//! Never asks for text, names, values or attributes. Prints only the compositor's own window address,
//! and only while the bus says that window's process owns the field.
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use zbus::{
    message::{Message, Type},
    zvariant::{
        serialized::{Context, Data},
        DynamicDeserialize, DynamicType, OwnedObjectPath, OwnedValue, BE, LE,
    },
};

pub const TOOLS: &[crate::Tool] = &[("mios-osk-focus.py", main)];

const ACTIVE: u32 = 1;
const DEFUNCT: u32 = 6;
const READ_ONLY: u32 = 43;
const ENABLED: u32 = 8;
const FOCUSED: u32 = 12;
const SHOWING: u32 = 25;
const VISIBLE: u32 = 30;
/// Editable, focused and sensitive: the states every field needs, all in the first word.
const FIELD: u32 = 1 << 7 | 1 << FOCUSED | 1 << 24;
const PASSWORD: u32 = 40;
/// Password, text, entry.
const TEXTS: [u32; 3] = [PASSWORD, 61, 79];
/// Dialog, frame, window.
const FRAMES: [u32; 3] = [16, 23, 69];
const DBUS: &str = "org.freedesktop.DBus";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const EVENTS: &str = "org.a11y.atspi.Event.Object";
const PATIENCE: Duration = Duration::from_millis(180);
/// The shell drops a report that is not repeated within 900 ms.
const HEARTBEAT: Duration = Duration::from_millis(300);
/// GTK 3 tells of the focus some milliseconds before the field's states have it.
const SETTLE: Duration = Duration::from_millis(30);
/// How often a window without a known field is searched again.
const SEARCH: Duration = Duration::from_secs(2);
/// Parents between a field and its window. Web editors in a desktop shell have more than 32.
const MOST_PARENTS: usize = 64;
const LARGEST_MESSAGE: usize = 1 << 20;
const MOST_EVENTS: usize = 256;

/// An object: its application's bus name and its path.
type Node = (String, OwnedObjectPath);

fn has(states: &[u32], bit: u32) -> bool {
    let word = states.get(bit as usize / 32);
    word.is_some_and(|word| word & 1 << (bit % 32) != 0)
}

fn editable(states: &[u32], role: u32) -> bool {
    let needed = states.first().is_some_and(|word| word & FIELD == FIELD);
    // GTK 4 never says that its text fields are enabled.
    let on_screen = TEXTS.contains(&role) && has(states, SHOWING) && has(states, VISIBLE);
    let usable = has(states, ENABLED) || on_screen;
    needed && usable && !has(states, DEFUNCT) && !has(states, READ_ONLY)
}

/// `:1.23`, the only names that identify one connection.
fn unique(name: &str) -> bool {
    let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let name = name.strip_prefix(':');
    name.is_some_and(|name| name.contains('.') && name.split('.').all(number))
}

fn mine(path: &Path) -> bool {
    // SAFETY: getuid cannot fail.
    path.metadata()
        .is_ok_and(|found| found.uid() == unsafe { libc::getuid() })
}

/// The control group of the sandboxed application that /proc/PID/cgroup describes.
fn flatpak_scope(cgroup: &str) -> Option<&str> {
    let mut paths = cgroup.lines().filter_map(|line| line.strip_prefix("0::"));
    paths.find(|path| {
        let leaf = path.rsplit('/').next().unwrap_or_default();
        leaf.starts_with("app-flatpak-") && leaf.ends_with(".scope")
    })
}

/// Which descriptors have something to read or are closed, waiting until then or `until`.
fn ready<const N: usize>(fds: [i32; N], until: Option<Instant>) -> [bool; N] {
    let mut fds = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let left = until.map(|until| until.saturating_duration_since(Instant::now()));
    let wait = left.map_or(-1, |left| left.as_micros().div_ceil(1000) as i32);
    // SAFETY: the array is valid for its length. A failed poll leaves every revents zero.
    unsafe { libc::poll(fds.as_mut_ptr(), N as _, wait) };
    fds.map(|fd| fd.revents != 0)
}

/// What `dial` takes for a unix:path= or unix:abstract= bus address. zbus leaves %XX as it is.
fn socket_name(address: &str) -> Option<Vec<u8>> {
    let mut name = None;
    for option in address.strip_prefix("unix:")?.split(',') {
        let (key, value) = option.split_once('=')?;
        let start: &[u8] = match key {
            "path" => b"",
            "abstract" => b"\0",
            _ => continue,
        };
        let mut parts = value.split('%');
        let mut bytes = [start, parts.next()?.as_bytes()].concat();
        for part in parts {
            let byte = u8::from_str_radix(part.get(..2)?, 16).ok()?;
            bytes.push(Some(byte).filter(|byte| *byte != 0)?);
            bytes.extend(&part.as_bytes()[2..]);
        }
        if name.replace(bytes).is_some() {
            return None;
        }
    }
    name
}

/// Connect to a socket path, or an abstract name after a NUL. std cannot bound the wait for a peer
/// that has stopped accepting.
fn dial(name: &[u8], patience: Duration) -> Option<UnixStream> {
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let room = address.sun_path.get_mut(..name.len())?;
    for (to, from) in room.iter_mut().zip(name) {
        *to = *from as _;
    }
    let size = std::mem::offset_of!(libc::sockaddr_un, sun_path) + name.len();
    // SAFETY: the new descriptor is owned by the stream alone, and `size` lies within `address`.
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        let stream = (fd >= 0).then(|| UnixStream::from_raw_fd(fd))?;
        stream.set_write_timeout(Some(patience)).ok()?;
        stream.set_read_timeout(Some(patience)).ok()?;
        (libc::connect(fd, (&raw const address).cast(), size as _) == 0).then_some(stream)
    }
}

/// The sender, path and new state of a "focused" event. Its payload, which may hold content, stays unread.
fn focus_event(message: &Message) -> Option<(String, String, bool)> {
    let header = message.header();
    if header.interface()? != EVENTS || header.member()? != "StateChanged" {
        return None;
    }
    let body = message.body();
    let ((detail, on), _) = body.data().deserialize::<(&str, i32)>().ok()?;
    let from = (header.sender()?.to_string(), header.path()?.to_string());
    (detail == "focused").then_some((from.0, from.1, on != 0))
}

/// A message bus connection without threads: events that arrive during a call wait in `events`.
struct Bus {
    stream: UnixStream,
    input: Vec<u8>,
    events: VecDeque<(String, String, bool)>,
    closed: bool,
}

impl Bus {
    fn new(stream: UnixStream) -> Bus {
        Bus {
            stream,
            input: vec![],
            events: VecDeque::new(),
            closed: false,
        }
    }

    /// Log in to the first of the `;`-separated addresses that answers.
    fn connect(addresses: &str) -> Option<Bus> {
        addresses.split(';').find_map(|address| {
            let mut stream = dial(&socket_name(address)?, PATIENCE)?;
            // SAFETY: getuid cannot fail.
            let uid = unsafe { libc::getuid() }.to_string();
            let uid: String = uid.bytes().map(|digit| format!("{digit:02x}")).collect();
            write!(stream, "\0AUTH EXTERNAL {uid}\r\n").ok()?;
            let mut answer = vec![];
            while !answer.ends_with(b"\n") && answer.len() < 256 {
                let mut byte = [0];
                stream.read_exact(&mut byte).ok()?;
                answer.push(byte[0]);
            }
            answer.starts_with(b"OK ").then_some(())?;
            stream.write_all(b"BEGIN\r\n").ok()?;
            let mut bus = Bus::new(stream);
            bus.daemon::<String>("Hello", &())?;
            Some(bus)
        })
    }

    fn receive(&mut self) {
        let mut chunk = [0; 4096];
        match self.stream.read(&mut chunk) {
            Ok(0) | Err(_) => self.closed = true,
            Ok(count) => self.input.extend(&chunk[..count]),
        }
    }

    /// The next message received, after moving the events before it to the queue.
    fn next(&mut self) -> Option<Message> {
        loop {
            let head = *self.input.first_chunk::<16>()?;
            let little = head[0] == b'l';
            let number = |at: usize| {
                let bytes = [head[at], head[at + 1], head[at + 2], head[at + 3]];
                let read = [u32::from_be_bytes, u32::from_le_bytes][usize::from(little)];
                read(bytes) as usize
            };
            let size = 16 + number(12).next_multiple_of(8) + number(4);
            if size > LARGEST_MESSAGE {
                self.closed = true;
                self.input.clear();
            }
            if self.input.len() < size {
                return None;
            }
            let bytes: Vec<u8> = self.input.drain(..size).collect();
            let context = Context::new_dbus(if little { LE } else { BE }, 0);
            // SAFETY: the bytes are only read through checked deserialisation.
            let Ok(message) = (unsafe { Message::from_bytes(Data::new(bytes, context)) }) else {
                self.closed = true;
                return None;
            };
            if message.message_type() != Type::Signal {
                return Some(message);
            }
            if self.events.len() == MOST_EVENTS {
                self.events.pop_front();
            }
            self.events.extend(focus_event(&message));
        }
    }

    fn call<R: for<'d> DynamicDeserialize<'d>>(
        &mut self,
        [to, path, interface, method]: [&str; 4],
        body: &(impl serde::Serialize + DynamicType),
    ) -> Option<R> {
        let call = Message::method_call(path, method).ok()?;
        let call = call.destination(to).ok()?.interface(interface).ok()?;
        let call = call.build(body).ok()?;
        let serial = Some(call.primary_header().serial_num());
        let until = Instant::now() + PATIENCE;
        self.closed |= self.stream.write_all(call.data()).is_err();
        while !self.closed && Instant::now() < until {
            if ready([self.stream.as_raw_fd()], Some(until))[0] {
                self.receive();
            }
            while let Some(reply) = self.next() {
                if reply.header().reply_serial() == serial {
                    let good = reply.message_type() == Type::MethodReturn;
                    return good.then(|| reply.body().deserialize().ok())?;
                }
            }
        }
        None
    }

    fn daemon<R: for<'d> DynamicDeserialize<'d>>(
        &mut self,
        method: &str,
        body: &(impl serde::Serialize + DynamicType),
    ) -> Option<R> {
        self.call([DBUS, "/org/freedesktop/DBus", DBUS, method], body)
    }
}

/// The compositor's answer. Any other type of value here refuses the window.
#[derive(Deserialize)]
struct Window {
    address: String,
    pid: u32,
    hidden: Option<bool>,
    mapped: Option<bool>,
}

struct Focus<W> {
    bus: Bus,
    /// RUNTIME/hypr/INSTANCE/.socket.sock; empty when the environment names no compositor.
    compositor: PathBuf,
    /// The field last reported: sender, path and window address.
    current: Option<(String, String, String)>,
    /// The window address, and whether the field is for a password.
    target: Option<(String, bool)>,
    generation: u64,
    /// The active window when a field was last found or looked for, and when to look again.
    searched: Option<(String, u32)>,
    next_search: Instant,
    out: W,
}

impl<W: Write> Focus<W> {
    fn new(bus: Bus, compositor: PathBuf, out: W) -> Self {
        Focus {
            bus,
            compositor,
            current: None,
            target: None,
            generation: 0,
            searched: None,
            next_search: Instant::now(),
            out,
        }
    }

    /// Address and process of the active window.
    fn front(&self) -> Option<(String, u32)> {
        const LONGEST: usize = 32768;
        if !mine(self.compositor.ancestors().nth(3)?) || !mine(&self.compositor) {
            return None;
        }
        let name = self.compositor.as_os_str().as_bytes();
        let mut stream = dial(name, Duration::from_millis(150))?;
        stream.write_all(b"j/activewindow").ok()?;
        let mut answer = vec![];
        let mut limited = stream.take(LONGEST as u64 + 1);
        limited.read_to_end(&mut answer).ok()?;
        if answer.len() > LONGEST {
            return None;
        }
        let window: Window = serde_json::from_slice(&answer).ok()?;
        let digits = window.address.strip_prefix("0x")?;
        let good = !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_hexdigit())
            && window.pid >= 2
            && window.hidden != Some(true)
            && window.mapped != Some(false);
        good.then(|| (window.address.to_lowercase(), window.pid))
    }

    /// Whether the connection belongs to this user and to process `pid` or its sandbox.
    fn owns(&mut self, sender: &str, pid: u32) -> bool {
        let user: Option<u32> = self.bus.daemon("GetConnectionUnixUser", &sender);
        // SAFETY: getuid cannot fail.
        if user != Some(unsafe { libc::getuid() }) {
            return false;
        }
        let owner: Option<u32> = self.bus.daemon("GetConnectionUnixProcessID", &sender);
        let group = |pid| std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok();
        let sandbox = |pid| flatpak_scope(&group(pid)?).map(str::to_owned);
        owner.is_some_and(|owner| {
            owner == pid || sandbox(owner).is_some_and(|scope| Some(scope) == sandbox(pid))
        })
    }

    fn states(&mut self, sender: &str, path: &str) -> Option<Vec<u32>> {
        self.bus.call([sender, path, ACCESSIBLE, "GetState"], &())
    }

    /// The field's states, asked once more if only the focus is missing.
    fn settled(&mut self, sender: &str, path: &str) -> Option<Vec<u32>> {
        let states = self.states(sender, path)?;
        if states.first()? & FIELD != FIELD & !(1 << FOCUSED) {
            return Some(states);
        }
        std::thread::sleep(SETTLE);
        self.states(sender, path)
    }

    fn role(&mut self, sender: &str, path: &str) -> Option<u32> {
        self.bus.call([sender, path, ACCESSIBLE, "GetRole"], &())
    }

    fn parent(&mut self, sender: &str, path: &str) -> Option<String> {
        let get = [sender, path, "org.freedesktop.DBus.Properties", "Get"];
        let parent: OwnedValue = self.bus.call(get, &(ACCESSIBLE, "Parent"))?;
        let (bus, path) = Node::try_from(parent).ok()?;
        (bus == sender && path.as_str() != "/").then(|| path.to_string())
    }

    /// The target `path` is, if it is an editable field with the focus in the active window.
    fn check(&mut self, sender: &str, path: &str) -> Option<(String, bool)> {
        let until = Instant::now() + Duration::from_millis(250);
        let front = self.front()?;
        if !self.owns(sender, front.1) {
            return None;
        }
        let states = self.settled(sender, path)?;
        let role = self.role(sender, path)?;
        if !editable(&states, role) {
            return None;
        }
        // The process may own several windows: the field's own one has to be active.
        let mut seen = vec![path.to_owned()];
        while seen.len() <= MOST_PARENTS && Instant::now() <= until {
            let above = self.parent(sender, seen.last()?)?;
            if seen.contains(&above) {
                return None;
            }
            if FRAMES.contains(&self.role(sender, &above)?) {
                // The focus or the field may have changed during the calls above.
                let still = has(&self.states(sender, &above)?, ACTIVE)
                    && self.front()? == front
                    && self.owns(sender, front.1)
                    && self.role(sender, path)? == role
                    && editable(&self.states(sender, path)?, role)
                    && Instant::now() <= until;
                return still.then_some((front.0, role == PASSWORD));
            }
            seen.push(above);
        }
        None
    }

    fn emit(&mut self, target: Option<&(String, bool)>) {
        let (address, sensitive) = target.map_or(("", false), |found| (&found.0, found.1));
        let line = format!(
            "{{\"address\": \"{address}\", \"sensitive\": {sensitive}, \"generation\": {}}}\n",
            self.generation
        );
        if self.out.write_all(line.as_bytes()).is_err() || self.out.flush().is_err() {
            // The shell that reads this is gone.
            std::process::exit(1);
        }
    }

    fn publish(&mut self, target: Option<(String, bool)>) {
        if target != self.target {
            self.emit(target.as_ref());
            self.target = target;
        }
    }

    fn clear(&mut self) {
        self.generation += u64::from(self.current.take().is_some());
        self.publish(None);
    }

    fn admit(&mut self, sender: &str, path: &str, target: (String, bool)) {
        self.searched = self.front();
        self.next_search = Instant::now() + SEARCH;
        let field = Some((sender.into(), path.into(), target.0.clone()));
        if self.current != field {
            self.current = field;
            self.generation += 1;
            self.target = None;
        }
        self.publish(Some(target));
    }

    fn event(&mut self, sender: &str, path: &str, focused: bool) {
        if !unique(sender) || path == "/" {
            return;
        }
        if !focused {
            let current = self.current.as_ref();
            if current.is_some_and(|field| field.0 == sender && field.1 == path) {
                self.clear();
            }
        } else if let Some(target) = self.check(sender, path) {
            self.admit(sender, path, target);
        } else if let Some(front) = self.front() {
            // Another application's event leaves the current field alone.
            if self.owns(sender, front.1) {
                self.clear();
            }
        }
    }

    /// Report the current field again, or that it is no longer one.
    fn heartbeat(&mut self) {
        let Some((sender, path, address)) = self.current.clone() else {
            return;
        };
        match self.check(&sender, &path) {
            Some(target) if target.0 == address => {
                self.emit(Some(&target));
                self.target = Some(target);
            }
            _ => self.clear(),
        }
    }

    /// The heartbeat. Without a field it looks for one: at once in another window, which may hold a field
    /// that got the focus long ago, and every two seconds in the same one.
    fn reconcile(&mut self) {
        self.heartbeat();
        let now = Instant::now();
        if self.current.is_some() {
            self.next_search = now + SEARCH;
            return;
        }
        let front = self.front();
        if front != self.searched {
            self.searched = front;
            self.next_search = now;
        }
        if self.searched.is_some() && now >= self.next_search {
            self.next_search = now + SEARCH;
            self.search();
        }
    }

    /// Find the field that got the focus without an event. Asks each application of the
    /// active window for at most two matches and never walks its tree; more than one match is no answer.
    fn search(&mut self) -> Option<()> {
        let until = Instant::now() + Duration::from_millis(500);
        let front = self.front()?;
        let children = [
            REGISTRY,
            "/org/a11y/atspi/accessible/root",
            ACCESSIBLE,
            "GetChildren",
        ];
        let applications: Vec<Node> = self.bus.call(children, &())?;
        if applications.len() > 128 {
            return None;
        }
        let mut found = None;
        for (sender, root) in HashSet::<Node>::from_iter(applications) {
            if Instant::now() > until {
                return None;
            }
            if !unique(&sender) || root.as_str() == "/" || !self.owns(&sender, front.1) {
                continue;
            }
            if self.front()? != front {
                return None;
            }
            // All of these states, and any attributes, roles and interfaces.
            let states = vec![(FIELD | 1 << ENABLED) as i32, 0];
            let any = HashMap::<&str, &str>::new();
            let rule = (
                states,
                1,
                any,
                1,
                vec![0; 5],
                1,
                Vec::<&str>::new(),
                1,
                false,
            );
            let find = [
                &sender,
                root.as_str(),
                "org.a11y.atspi.Collection",
                "GetMatches",
            ];
            let matches: Vec<Node> = self.bus.call(find, &(rule, 1u32, 2, true))?;
            match &matches[..] {
                [] => continue,
                [(bus, path)] if *bus == sender && path.as_str() != "/" => {
                    let target = self.check(&sender, path.as_str());
                    if let Some(target) = target.filter(|target| target.0 == front.0) {
                        if found.replace((sender, path.clone(), target)).is_some() {
                            return None;
                        }
                    }
                }
                _ => return None,
            }
        }
        let (sender, path, target) = found?;
        if Instant::now() <= until && self.front()? == front {
            self.admit(&sender, path.as_str(), target);
        }
        Some(())
    }

    /// Report until `stop` is readable (Ok) or the bus is gone.
    fn serve(&mut self, stop: i32) -> Result<(), &'static str> {
        self.emit(None);
        self.search();
        let mut beat = Instant::now() + HEARTBEAT;
        loop {
            // The last call may have read more than its reply.
            while self.bus.next().is_some() {}
            let idle = self.bus.events.is_empty() && !self.bus.closed;
            let next = if idle { beat } else { Instant::now() };
            let [stopped, input] = ready([stop, self.bus.stream.as_raw_fd()], Some(next));
            if stopped {
                self.clear();
                return Ok(());
            }
            if input {
                self.bus.receive();
            }
            if beat <= Instant::now() {
                self.reconcile();
                beat = Instant::now() + HEARTBEAT;
            } else if let Some((sender, path, focused)) = self.bus.events.pop_front() {
                self.event(&sender, &path, focused);
            } else if self.bus.closed {
                self.clear();
                return Err("bus-closed");
            }
        }
    }
}

fn compositor() -> Option<PathBuf> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    let instance = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let good = runtime.is_absolute() && !instance.is_empty() && instance.bytes().all(word);
    good.then(|| runtime.join("hypr").join(instance).join(".socket.sock"))
}

fn accessibility_bus() -> Option<String> {
    let session = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().or_else(|| {
        let socket = Path::new(&std::env::var_os("XDG_RUNTIME_DIR")?).join("bus");
        mine(&socket).then(|| format!("unix:path={}", socket.display()))
    })?;
    let a11y = "org.a11y.Bus";
    Bus::connect(&session)?.call([a11y, "/org/a11y/bus", a11y, "GetAddress"], &())
}

fn run() -> Result<(), &'static str> {
    // SAFETY: geteuid cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return Err("invalid-user");
    }
    let address = accessibility_bus().ok_or("session-bus-unavailable")?;
    let mut bus = Bus::connect(&address).ok_or("accessibility-bus-unavailable")?;
    let events = format!("type='signal',interface='{EVENTS}',member='StateChanged',arg0='focused'");
    let register = [
        REGISTRY,
        "/org/a11y/atspi/registry",
        REGISTRY,
        "RegisterEvent",
    ];
    bus.daemon::<()>("AddMatch", &events)
        .and_then(|()| {
            let wanted = ("object:state-changed:focused", Vec::<&str>::new(), "");
            bus.call::<()>(register, &wanted)
        })
        .ok_or("registration-failed")?;
    let mut stops = std::mem::MaybeUninit::uninit();
    // SAFETY: sigemptyset initialises the set before the other calls read it.
    let stop = unsafe {
        libc::sigemptyset(stops.as_mut_ptr());
        libc::sigaddset(stops.as_mut_ptr(), libc::SIGTERM);
        libc::sigaddset(stops.as_mut_ptr(), libc::SIGINT);
        libc::sigprocmask(libc::SIG_BLOCK, stops.as_ptr(), std::ptr::null_mut());
        libc::signalfd(-1, stops.as_ptr(), libc::SFD_CLOEXEC)
    };
    if stop < 0 {
        return Err("internal-error");
    }
    Focus::new(bus, compositor().unwrap_or_default(), std::io::stdout()).serve(stop)
}

/// The shell matches these fixed reasons; nothing an application supplied may appear here.
fn main(_args: &[String]) -> i32 {
    let Err(reason) = run() else {
        return 0;
    };
    let _ = writeln!(std::io::stderr(), "mios-osk-focus: {reason}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::net::UnixListener,
        sync::{Arc, Mutex},
    };

    /// What the fake compositor and the fake applications answer.
    struct Desktop {
        /// The active windows, one per question; the last stays.
        fronts: Vec<(&'static str, u32)>,
        /// User and process of the application.
        uid: u32,
        pid: u32,
        field: Vec<u32>,
        /// So many answers about the field do not have the focus yet.
        late: u32,
        frame: Vec<u32>,
        role: u32,
        parent: &'static str,
        /// Parents up to the window; 0 for a parent that is its own.
        depth: usize,
        applications: Vec<(&'static str, &'static str)>,
        /// None: the application has no such interface.
        matches: Option<Vec<(&'static str, &'static str)>>,
        /// Bytes that follow the registry's answer in one write.
        trailing: Vec<u8>,
        /// Applications that were asked for matches.
        asked: Vec<String>,
        /// Every method that was called, of the bus, the registry and the applications.
        called: Vec<String>,
        /// Nothing answers about the field any more.
        silent: bool,
    }

    type Shared = Arc<Mutex<Desktop>>;

    fn states(bits: &[u32]) -> Vec<u32> {
        let mut words = vec![0; 2];
        bits.iter()
            .for_each(|bit| words[*bit as usize / 32] |= 1 << (bit % 32));
        words
    }

    fn nodes(list: &[(&str, &str)]) -> Vec<Node> {
        let node =
            |(bus, path): &(&str, &str)| (bus.to_string(), path.to_string().try_into().unwrap());
        list.iter().map(node).collect()
    }

    /// The reply an application, the registry or the bus itself gives to `call`.
    fn answer(desktop: &Shared, call: &Message) -> zbus::Result<Message> {
        let mut now = desktop.lock().unwrap();
        let header = call.header();
        let (to, path) = (header.destination().unwrap(), header.path().unwrap());
        let field = path.starts_with("/entry");
        now.called.push(header.member().unwrap().to_string());
        if field && now.silent {
            return Message::error(&header, "org.freedesktop.DBus.Error.NoReply")?.build(&"gone");
        }
        let reply = Message::method_return(&header)?;
        match header.member().unwrap().as_str() {
            "GetConnectionUnixUser" => reply.build(&now.uid),
            "GetConnectionUnixProcessID" => {
                let who: String = call.body().deserialize()?;
                reply.build(&if who == ":1.2" { now.pid } else { u32::MAX })
            }
            "GetState" if field && now.late > 0 => {
                now.late -= 1;
                reply.build(&vec![now.field[0] & !(1 << FOCUSED), now.field[1]])
            }
            "GetState" => reply.build(if field { &now.field } else { &now.frame }),
            "GetRole" if path.as_str() == "/frame" => reply.build(&23u32),
            "GetRole" => reply.build(&if field { now.role } else { 39 }),
            "Get" => {
                let above = 1 + path.trim_start_matches("/n").parse::<usize>().unwrap_or(0);
                let above = match now.depth {
                    0 => "/cycle".into(),
                    depth if depth == above => "/frame".into(),
                    _ => format!("/n{above}"),
                };
                let above: OwnedObjectPath = above.try_into().unwrap();
                reply.build(&zbus::zvariant::Value::from((now.parent, above)))
            }
            "GetChildren" => reply.build(&nodes(&now.applications)),
            "GetMatches" if now.matches.is_some() => {
                now.asked.push(to.to_string());
                reply.build(&nodes(now.matches.as_ref().unwrap()))
            }
            _ => Message::error(&header, "org.test.Unknown")?.build(&"no"),
        }
    }

    /// A focus reporter whose bus and compositor are threads, and the bus's end of the connection.
    fn reporter(dir: &Path, desktop: &Shared) -> (Focus<Vec<u8>>, UnixStream) {
        let compositor = dir.join("hypr/test_1/.socket.sock");
        std::fs::create_dir_all(compositor.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&compositor).unwrap();
        let windows = desktop.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().map_while(Result::ok) {
                stream.read_exact(&mut [0; 14]).unwrap();
                let fronts = &mut windows.lock().unwrap().fronts;
                let (address, pid) = fronts[0];
                fronts.drain(..usize::from(fronts.len() > 1));
                let window = format!(r#"{{"address":"{address}","pid":{pid},"title":"é"}}"#);
                stream.write_all(window.as_bytes()).unwrap();
            }
        });
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (mut bus, desktop) = (Bus::new(theirs.try_clone().unwrap()), desktop.clone());
        std::thread::spawn(move || {
            while !bus.closed {
                bus.receive();
                while let Some(call) = bus.next() {
                    let reply = answer(&desktop, &call).unwrap();
                    let mut sent = reply.data().to_vec();
                    if call.header().member().unwrap() == "GetChildren" {
                        sent.append(&mut desktop.lock().unwrap().trailing);
                    }
                    bus.stream.write_all(&sent).unwrap();
                }
            }
        });
        (Focus::new(Bus::new(ours), compositor, vec![]), theirs)
    }

    /// The lines written since the last call, as `address sensitive generation`.
    fn lines(focus: &mut Focus<Vec<u8>>) -> String {
        let text = String::from_utf8(std::mem::take(&mut focus.out)).unwrap();
        let keys = [
            "{\"address\": \"",
            "\", \"sensitive\":",
            ", \"generation\":",
            "}",
        ];
        let text = keys.iter().fold(text, |text, key| text.replace(key, ""));
        text.trim_end().replace('\n', ";")
    }

    fn desktop() -> Desktop {
        Desktop {
            fronts: vec![("0xABC", 100)],
            uid: unsafe { libc::getuid() },
            pid: 100,
            field: states(&[7, 8, 12, 24]),
            late: 0,
            frame: states(&[ACTIVE]),
            role: 79,
            parent: ":1.2",
            depth: 1,
            applications: vec![(":1.2", "/app"), (":1.3", "/other"), (":1.2", "/app")],
            matches: Some(vec![(":1.2", "/entry1")]),
            trailing: vec![],
            asked: vec![],
            called: vec![],
            silent: false,
        }
    }

    /// Steps: `+N` and `-N` focus and blur field N, `!` heartbeat, `?` search. A change made between
    /// the two scripts tells what the reporter does about it. The outputs are the Python program's.
    #[test]
    fn only_a_focused_editable_field_of_the_active_window_is_reported() {
        type Change = fn(&mut Desktop);
        const METADATA: [&str; 7] = [
            "GetConnectionUnixUser",
            "GetConnectionUnixProcessID",
            "GetState",
            "GetRole",
            "Get", // the parent
            "GetChildren",
            "GetMatches",
        ];
        let same: Change = |_| ();
        let cases: [(&str, Change, &str, Change, &str, &str); 33] = [
            (
                "focus",
                same,
                "+1",
                same,
                "!",
                "0xabc false 1;0xabc false 1",
            ),
            ("password", |d| d.role = 40, "+1", same, "", "0xabc true 1"),
            (
                "late focus",
                |d| d.late = 1,
                "+1",
                same,
                "",
                "0xabc false 1",
            ),
            ("no focus", |d| d.late = 9, "+1", same, "", ""),
            (
                "not editable",
                |d| d.field = states(&[8, 12, 24]),
                "+1?",
                same,
                "",
                "",
            ),
            (
                "GTK 4 text",
                |d| (d.field, d.role) = (states(&[7, 12, 24, 25, 30]), 61),
                "+1",
                same,
                "",
                "0xabc false 1",
            ),
            (
                "not enabled, not a text",
                |d| (d.field, d.role) = (states(&[7, 12, 24, 25, 30]), 39),
                "+1",
                same,
                "",
                "",
            ),
            (
                "not enabled, not on screen",
                |d| d.field = states(&[7, 12, 24, 30]),
                "+1",
                same,
                "",
                "",
            ),
            (
                "not enabled, not visible",
                |d| d.field = states(&[7, 12, 24, 25]),
                "+1",
                same,
                "",
                "",
            ),
            (
                "turns into a password",
                same,
                "+1",
                |d| d.role = 40,
                "!",
                "0xabc false 1;0xabc true 1",
            ),
            ("parent in a circle", |d| d.depth = 0, "+1", same, "", ""),
            ("read only", |d| d.field[1] = 1 << 11, "+1", same, "", ""),
            (
                "short states",
                |d| d.field.truncate(1),
                "+1",
                same,
                "",
                "0xabc false 1",
            ),
            ("no states", |d| d.field.clear(), "+1", same, "", ""),
            (
                "other process",
                |d| d.pid = 999_999_999,
                "+1?",
                same,
                "",
                "",
            ),
            ("other user", |d| d.uid += 1, "+1?", same, "", ""),
            ("inactive frame", |d| d.frame.clear(), "+1", same, "", ""),
            ("foreign parent", |d| d.parent = ":1.3", "+1", same, "", ""),
            (
                "bad window address",
                |d| d.fronts[0].0 = "0xg",
                "+1",
                same,
                "",
                "",
            ),
            (
                "window race",
                |d| d.fronts.push(("0xdef", 100)),
                "+1",
                same,
                "",
                "",
            ),
            (
                "other window",
                same,
                "+1",
                |d| d.fronts[0].0 = "0xdef",
                "!",
                "0xabc false 1; false 2",
            ),
            (
                "next field",
                same,
                "+1+2",
                same,
                "-1-2",
                "0xabc false 1;0xabc false 2; false 3",
            ),
            (
                "defunct",
                same,
                "+1",
                |d| d.field[0] |= 1 << DEFUNCT,
                "!",
                "0xabc false 1; false 2",
            ),
            (
                "bus error",
                same,
                "+1",
                |d| d.silent = true,
                "!",
                "0xabc false 1; false 2",
            ),
            (
                "refused here",
                same,
                "+1",
                |d| d.field.clear(),
                "+2",
                "0xabc false 1; false 2",
            ),
            (
                "refused elsewhere",
                same,
                "+1",
                |d| d.pid = 7,
                "+2",
                "0xabc false 1",
            ),
            (
                "found at start",
                same,
                "?",
                same,
                "?+2",
                "0xabc false 1;0xabc false 2",
            ),
            (
                "ambiguous",
                |d| d.matches = Some(vec![(":1.2", "/entry1"), (":1.2", "/entry2")]),
                "?",
                same,
                "",
                "",
            ),
            (
                "foreign match",
                |d| d.matches = Some(vec![(":1.3", "/entry1")]),
                "?",
                same,
                "",
                "",
            ),
            ("no match", |d| d.matches = Some(vec![]), "?", same, "", ""),
            (
                "no matching interface",
                |d| d.matches = None,
                "?",
                same,
                "+1",
                "0xabc false 1",
            ),
            (
                "two applications",
                |d| d.applications.push((":1.2", "/app2")),
                "?",
                same,
                "",
                "",
            ),
            (
                "too many applications",
                |d| d.applications = vec![(":1.2", "/app"); 129],
                "?",
                same,
                "",
                "",
            ),
        ];
        for (name, before, first, between, second, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            let shared = Arc::new(Mutex::new(desktop()));
            before(&mut shared.lock().unwrap());
            let (mut focus, _bus) = reporter(dir.path(), &shared);
            for (script, change) in [(first, between), (second, same)] {
                for (at, step) in script.char_indices() {
                    let field = format!("/entry{}", script[at + 1..].chars().next().unwrap_or('0'));
                    match step {
                        '+' | '-' => focus.event(":1.2", &field, step == '+'),
                        '!' => focus.heartbeat(),
                        '?' if focus.current.is_none() => drop(focus.search()),
                        _ => (),
                    }
                }
                change(&mut shared.lock().unwrap());
            }
            assert_eq!(lines(&mut focus), expected, "{name}");
            let asked = std::mem::take(&mut shared.lock().unwrap().asked);
            assert!(asked.iter().all(|bus| bus == ":1.2"), "{name}: {asked:?}");
            // Metadata only: never a field's text or name (GetText, GetItems, GetName).
            for call in &shared.lock().unwrap().called {
                assert!(METADATA.contains(&call.as_str()), "{name}: {call}");
            }
            if name == "too many applications" {
                assert!(asked.is_empty(), "{name}");
            }
        }
        let scope = "/user.slice/app-flatpak-org.test-1.scope";
        for (cgroup, expected) in [
            (format!("1:cpu:/x\n0::{scope}\n"), Some(scope)),
            (format!("0::{scope}/leaf\n"), None),
            (format!("1::{scope}\n"), None),
        ] {
            assert_eq!(flatpak_scope(&cgroup), expected);
        }
        for (address, expected) in [
            ("unix:path=/a%2eb%5F,guid=1", Some("/a.b_")),
            ("unix:abstract=a", Some("\0a")),
            ("unix:path=/a,abstract=b", None),
            ("unix:path=/a%2", None),
            ("unix:path=/a%00", None),
            ("unix:path=/a,", None),
            ("unix:guid=1", None),
            ("tcp:path=/a", None),
        ] {
            let expected = expected.map(|name| name.as_bytes().to_vec());
            assert_eq!(socket_name(address), expected, "{address}");
        }
        for (name, good) in [
            (":1.2", true),
            (":1", false),
            ("1.2", false),
            (":1.", false),
            (":a.2", false),
        ] {
            assert_eq!(unique(name), good, "{name}");
        }
    }

    #[test]
    fn a_field_deep_in_its_window_is_found_within_the_limits() {
        for (depth, active, found) in [
            (33, true, true),
            (33, false, false),
            (64, true, true),
            (65, true, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let frame = states(if active { &[ACTIVE] } else { &[] });
            let shared = Arc::new(Mutex::new(Desktop {
                depth,
                frame,
                ..desktop()
            }));
            let (mut focus, _bus) = reporter(dir.path(), &shared);
            // A busy machine can need more than the time one check has: what counts is a check that got to its end.
            let mut whole = (0..200).filter_map(|_| {
                shared.lock().unwrap().called.clear();
                let target = focus.check(":1.2", "/entry1");
                let asked = shared
                    .lock()
                    .unwrap()
                    .called
                    .iter()
                    .filter(|call| *call == "Get")
                    .count();
                (target.is_some() || asked == depth.min(MOST_PARENTS)).then_some(target)
            });
            let target = match found {
                true => whole.find(Option::is_some).flatten(),
                false => whole.next().expect("no check got to the last parent"),
            };
            let expected = found.then(|| ("0xabc".to_string(), false));
            assert_eq!(target, expected, "{depth} parents, active: {active}");
        }
    }

    /// A window that comes back tells of no focus event. Without a field the same window is asked again only after a while.
    #[test]
    fn a_field_is_found_again_when_its_window_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Arc::new(Mutex::new(desktop()));
        let (mut focus, _bus) = reporter(dir.path(), &shared);
        focus.event(":1.2", "/entry1", true);
        for (window, expected) in [
            (("0xdef", 101), " false 2"),
            (("0xabc", 100), "0xabc false 3"),
        ] {
            lines(&mut focus);
            shared.lock().unwrap().fronts = vec![window];
            focus.reconcile();
            assert_eq!(lines(&mut focus), expected);
        }
        shared.lock().unwrap().matches = Some(vec![]);
        focus.clear();
        let mut searches = |due: Instant| {
            focus.next_search = due;
            shared.lock().unwrap().asked.clear();
            focus.reconcile();
            focus.reconcile();
            let asked = shared.lock().unwrap().asked.len();
            asked
        };
        let now = Instant::now();
        assert_eq!([searches(now + SEARCH), searches(now)], [0, 1]);
    }

    /// Events from the bus, the heartbeat, and both ways to end: each clears the field first.
    #[test]
    fn events_are_served_until_the_bus_closes_or_a_stop_is_asked() {
        let event = |member: &str, detail: &str, on: i32| {
            let payload = zbus::zvariant::Value::from("DO_NOT_READ");
            let event = Message::signal("/entry1", EVENTS, member).unwrap();
            let body = (detail, on, 0, payload, HashMap::<&str, OwnedValue>::new());
            event.sender(":1.2").unwrap().build(&body).unwrap()
        };
        for (close, ended) in [(true, Err("bus-closed")), (false, Ok(()))] {
            let dir = tempfile::tempdir().unwrap();
            let noise = [
                event("StateChanged", "selected", 1),
                event("TextChanged", "focused", 1),
            ];
            let focused = event("StateChanged", "focused", 1);
            let desktop = Desktop {
                applications: vec![],
                trailing: [&noise[0].data()[..], noise[1].data(), focused.data()].concat(),
                ..desktop()
            };
            let (mut focus, bus) = reporter(dir.path(), &Arc::new(Mutex::new(desktop)));
            let (stop, mut asker) = UnixStream::pair().unwrap();
            let script = std::thread::spawn(move || {
                std::thread::sleep(HEARTBEAT * 9 / 4);
                match close {
                    true => bus.shutdown(std::net::Shutdown::Both).unwrap(),
                    false => asker.write_all(b"!").unwrap(),
                }
                asker
            });
            assert_eq!(focus.serve(stop.as_raw_fd()), ended);
            let written = lines(&mut focus);
            let mut written: Vec<&str> = written.split(';').collect();
            assert!(written.len() > 3, "no heartbeat: {written:?}");
            written.dedup();
            assert_eq!(written, [" false 0", "0xabc false 1", " false 2"]);
            script.join().unwrap();
        }
    }
}
