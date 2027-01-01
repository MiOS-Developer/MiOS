// AI-hint: `mios-inputd osk serve`: links the glass keyboard to the focused text field as the seat's input method, and tells mios-inputd whether a controller press belongs to the keyboard. Field text is never kept or logged.
// AI-related: usr/share/mios/quickshell/OskBridge.qml, usr/share/mios/quickshell/Sidebar.qml, src/runtime.rs (PadRoute),
// usr/share/mios/mios.toml [keybindings.global.controller.osk] [desktop.dock.osk]
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::nav::{BTN_DPAD_DOWN, BTN_DPAD_LEFT, BTN_DPAD_RIGHT, BTN_DPAD_UP};
use crate::router::{EV_ABS, EV_KEY};

// --- Controls and the routing wire format ------------------------------------------------------------------------

/// What a controller button does to the glass keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Control {
    Up,
    Down,
    Left,
    Right,
    Activate,
    Backspace,
    Space,
    Close,
}
impl Control {
    pub const ALL: [Control; 8] = [
        Control::Up,
        Control::Down,
        Control::Left,
        Control::Right,
        Control::Activate,
        Control::Backspace,
        Control::Space,
        Control::Close,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Control::Up => "up",
            Control::Down => "down",
            Control::Left => "left",
            Control::Right => "right",
            Control::Activate => "activate",
            Control::Backspace => "backspace",
            Control::Space => "space",
            Control::Close => "close",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == s)
    }
}

/// One routing request: `press <control>\n` or `release <control>\n`.
pub fn request_line(control: Control, pressed: bool) -> String {
    format!(
        "{} {}\n",
        if pressed { "press" } else { "release" },
        control.name()
    )
}
pub fn parse_request(line: &str) -> Option<(Control, bool)> {
    let (verb, control) = line.trim_end_matches(['\n', '\r']).split_once(' ')?;
    let pressed = match verb {
        "press" => true,
        "release" => false,
        _ => return None,
    };
    Some((Control::parse(control)?, pressed))
}
pub const ROUTED: &[u8] = b"routed\n";
pub const PASS: &[u8] = b"pass\n";

/// The controls of [keybindings.global.controller.osk].controls by evdev code. Unknown names were refused by
/// OskConfig::validate; they are skipped here.
pub fn control_map(controls: &BTreeMap<String, String>) -> BTreeMap<u16, Control> {
    controls
        .iter()
        .filter_map(|(b, c)| Some((crate::nav::button_code(b)?, Control::parse(c)?)))
        .collect()
}

/// The socket path, or None when the routing is off or the runtime dir is unusable.
pub fn socket_path(osk: &crate::config::OskConfig) -> Option<PathBuf> {
    if !osk.enabled || osk.controls.is_empty() {
        return None;
    }
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    runtime.is_absolute().then(|| runtime.join(&osk.socket))
}

fn peer_uid(fd: RawFd) -> Option<u32> {
    peer_credentials(fd).map(|cred| cred.uid)
}

fn peer_credentials(fd: RawFd) -> Option<libc::ucred> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len are valid for writes of the sizes passed; fd is an open socket owned by the caller.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (rc == 0 && len as usize == std::mem::size_of::<libc::ucred>()).then_some(cred)
}
fn own_uid() -> u32 {
    // SAFETY: getuid has no memory/ownership effects.
    unsafe { libc::getuid() }
}

/// mios-inputd's side: does this press (or release) belong to the keyboard now? No bridge, a bridge of another user,
/// a slow or malformed answer: false, and the button does what it does without a keyboard.
pub fn request(socket: &Path, control: Control, pressed: bool, timeout: Duration) -> bool {
    let Ok(mut s) = UnixStream::connect(socket) else {
        return false;
    };
    if peer_uid(s.as_raw_fd()) != Some(own_uid()) {
        return false;
    }
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    if s.write_all(request_line(control, pressed).as_bytes())
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 16];
    let mut n = 0;
    while n < buf.len() {
        match s.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => {
                n += k;
                if buf[..n].contains(&b'\n') {
                    break;
                }
            }
            Err(_) => return false,
        }
    }
    &buf[..n] == ROUTED
}

// --- mios-inputd: which pad inputs the keyboard holds --------------------------------------------------------------

/// What the pad loop does with one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filtered {
    /// The router gets the event unchanged.
    Pass,
    /// The keyboard took it; the router never sees it.
    Taken,
    /// The router gets the event with this value instead (a HAT that moved from a direction the router saw to one
    /// the keyboard took: the router sees the release of its own direction).
    PassAs(i32),
}

/// One pad's routing view: the inputs whose press the keyboard took, so their release (or their HAT return to
/// centre) goes to the keyboard too and nothing half-pressed reaches the desktop.
#[derive(Clone, Debug, Default)]
pub struct PadRoute {
    held: BTreeSet<u16>,
    hat: (i32, i32),
}
/// HAT directions are held under their BTN_DPAD_* code with this bit set, apart from the d-pad buttons.
const HAT_BIT: u16 = 0x8000;
impl PadRoute {
    pub fn holding(&self) -> bool {
        !self.held.is_empty()
    }
    /// `eligible`: nothing else owns the pad's buttons now (no captured app, no Guide layer, a graphical session of
    /// this user). `ask`: the bridge's answer for a press; for a release its answer is ignored.
    pub fn filter(
        &mut self,
        kind: u16,
        code: u16,
        value: i32,
        eligible: bool,
        controls: &BTreeMap<u16, Control>,
        ask: &mut dyn FnMut(Control, bool) -> bool,
    ) -> Filtered {
        if kind == EV_KEY {
            if value == 0 {
                if self.held.remove(&code) {
                    if let Some(c) = controls.get(&code) {
                        ask(*c, false);
                    }
                    return Filtered::Taken;
                }
                return Filtered::Pass;
            }
            if self.held.contains(&code) {
                return Filtered::Taken; // autorepeat of a held key
            }
            if value == 1 && eligible {
                if let Some(c) = controls.get(&code) {
                    if ask(*c, true) {
                        self.held.insert(code);
                        return Filtered::Taken;
                    }
                }
            }
            return Filtered::Pass;
        }
        if kind != EV_ABS || !(code == 16 || code == 17) {
            return Filtered::Pass;
        }
        let v = value.signum();
        let slot = if code == 16 {
            &mut self.hat.0
        } else {
            &mut self.hat.1
        };
        let old = std::mem::replace(slot, v);
        let dir = |v: i32| match (code, v) {
            (16, -1) => Some(BTN_DPAD_LEFT),
            (16, 1) => Some(BTN_DPAD_RIGHT),
            (17, -1) => Some(BTN_DPAD_UP),
            (17, 1) => Some(BTN_DPAD_DOWN),
            _ => None,
        };
        if v == old {
            return match dir(v) {
                Some(b) if self.held.contains(&(b | HAT_BIT)) => Filtered::Taken,
                _ => Filtered::Pass,
            };
        }
        let released = dir(old).is_some_and(|b| self.held.remove(&(b | HAT_BIT)));
        if released {
            if let Some(c) = dir(old).and_then(|b| controls.get(&b)) {
                ask(*c, false);
            }
        }
        let pressed = eligible
            && dir(v).is_some_and(|b| {
                controls.get(&b).is_some_and(|c| ask(*c, true)) && self.held.insert(b | HAT_BIT)
            });
        let router_holds_old = old != 0 && !released;
        match (pressed, released) {
            (true, _) if router_holds_old => Filtered::PassAs(0),
            (true, _) => Filtered::Taken,
            (false, true) if v == 0 => Filtered::Taken,
            _ => Filtered::Pass,
        }
    }
    /// The pad went away or resynced: every held input is released to the keyboard (so a repeat stops).
    pub fn release_all(
        &mut self,
        controls: &BTreeMap<u16, Control>,
        ask: &mut dyn FnMut(Control, bool) -> bool,
    ) {
        for code in std::mem::take(&mut self.held) {
            if let Some(c) = controls.get(&(code & !HAT_BIT)) {
                ask(*c, false);
            }
        }
        self.hat = (0, 0);
    }
}

// --- The input method's state ---------------------------------------------------------------------------------------

/// zwp_input_method_v2's double-buffered state: activate, deactivate and content_type apply on done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImState {
    /// False after `unavailable` (another input method holds the seat) until a new input method object is granted.
    pub available: bool,
    pub active: bool,
    pub purpose: u32,
    pub hint: u32,
    /// The number of done events: the serial a commit names.
    pub serial: u32,
    pub activation_generation: u32,
    voice_epoch: u32,
    pending_active: Option<bool>,
    pending_purpose: u32,
    pending_hint: u32,
}
impl Default for ImState {
    fn default() -> Self {
        Self {
            available: true,
            active: false,
            purpose: 0,
            hint: 0,
            serial: 0,
            activation_generation: 0,
            voice_epoch: 0,
            pending_active: None,
            pending_purpose: 0,
            pending_hint: 0,
        }
    }
}
/// text-input-v3 content hints that mark a field whose text must not be shown or remembered.
const HINT_HIDDEN_TEXT: u32 = 0x40;
const HINT_SENSITIVE_DATA: u32 = 0x80;
impl ImState {
    pub fn activate(&mut self) {
        // activate resets the content type to its initial state
        self.pending_active = Some(true);
        self.pending_purpose = 0;
        self.pending_hint = 0;
    }
    pub fn deactivate(&mut self) {
        self.pending_active = Some(false);
    }
    pub fn content_type(&mut self, hint: u32, purpose: u32) {
        if (hint, purpose) != (self.pending_hint, self.pending_purpose) {
            self.voice_epoch = self.voice_epoch.wrapping_add(1);
        }
        self.pending_hint = hint;
        self.pending_purpose = purpose;
    }
    pub fn done(&mut self) {
        self.serial = self.serial.wrapping_add(1);
        if let Some(a) = self.pending_active.take() {
            self.active = a;
            if a {
                self.activation_generation = self.activation_generation.wrapping_add(1);
            }
        }
        (self.purpose, self.hint) = if self.active {
            (self.pending_purpose, self.pending_hint)
        } else {
            (0, 0)
        };
    }
    pub fn unavailable(&mut self) {
        *self = Self {
            available: false,
            serial: self.serial,
            activation_generation: self.activation_generation,
            ..Self::default()
        };
    }
    pub fn sensitive(&self) -> bool {
        self.active
            && (matches!(self.purpose, 8 | 9)
                || self.hint & (HINT_HIDDEN_TEXT | HINT_SENSITIVE_DATA) != 0)
    }
}
/// text-input-v3 content_purpose names (the keyboard picks its layer from them).
pub fn purpose_name(purpose: u32) -> &'static str {
    match purpose {
        1 => "alpha",
        2 => "digits",
        3 => "number",
        4 => "phone",
        5 => "url",
        6 => "email",
        7 => "name",
        8 => "password",
        9 => "pin",
        10 => "date",
        11 => "time",
        12 => "datetime",
        13 => "terminal",
        _ => "normal",
    }
}

/// Text the keyboard may commit: printable, at most 256 bytes.
pub fn committable(text: &str) -> bool {
    !text.is_empty() && text.len() <= 256 && !text.chars().any(char::is_control)
}

/// What decides whether a press belongs to the keyboard: a text field has the input method, the keyboard is shown,
/// and this user's graphical session is the active one on its seat.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Routing {
    pub im: ImState,
    pub visible: bool,
    /// Shell explicitly requests navigation for a verified manual/accessibility target.
    pub navigation: bool,
    pub local: bool,
    pub physical_keyboard: Option<bool>,
}
impl Routing {
    pub fn routed(&self) -> bool {
        self.visible && self.local && ((self.im.available && self.im.active) || self.navigation)
    }
    pub fn state_json(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "state",
            "available": self.im.available,
            "active": self.im.active,
            "activation_generation": self.im.activation_generation,
            "voice_epoch": self.im.voice_epoch,
            "voice_stream": true,
            "purpose": if self.im.active { purpose_name(self.im.purpose) } else { "none" },
            "sensitive": self.im.sensitive(),
            "physical_keyboard": self.physical_keyboard,
            "local": self.local,
            "visible": self.visible,
            "navigation": self.navigation,
            "routed": self.routed(),
        })
    }
}

// --- Physical keyboards and the local seat --------------------------------------------------------------------------

/// Bus types that are never a keyboard someone types on: unknown, virtual (uinput: mios-vctl-keyboard) and CEC.
const VIRTUAL_BUS: [&str; 3] = ["0000", "0006", "001e"];

fn udev_props(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("E:")?.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}
/// A typing keyboard on `seat`: udev calls it a keyboard and it sits on a real bus under /sys/devices. Bluetooth
/// keyboards may appear under the UHID transport; other virtual nodes (uinput, emulated USB) never count. Power
/// buttons and CEC remotes are not ID_INPUT_KEYBOARD or sit on a refused bus.
pub fn keyboard_candidate(
    real: &str,
    bus: &str,
    props: &BTreeMap<String, String>,
    seat: &str,
) -> bool {
    if props.get("ID_INPUT_KEYBOARD").map(String::as_str) != Some("1")
        || props.get("ID_SEAT").map_or("seat0", String::as_str) != seat
    {
        return false;
    }
    if bus.len() != 4 || !bus.bytes().all(|b| b.is_ascii_hexdigit()) || VIRTUAL_BUS.contains(&bus) {
        return false;
    }
    if !real.starts_with("/sys/devices/virtual/") {
        return real.starts_with("/sys/devices/");
    }
    real.starts_with("/sys/devices/virtual/misc/uhid/")
        && bus == "0005"
        && props.get("ID_BUS").map(String::as_str) == Some("bluetooth")
}
/// `vvvv:pppp` (hex) -> (vendor, product); anything else is not a USB id.
pub fn usb_id(s: &str) -> Option<(u16, u16)> {
    let (v, p) = s.split_once(':')?;
    let hex = |x: &str| {
        (x.len() == 4 && x.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| u16::from_str_radix(x, 16).ok())
            .flatten()
    };
    Some((hex(v)?, hex(p)?))
}
/// A USB device whose first HID interface speaks the boot MOUSE protocol is a mouse, whatever keyboard interfaces it
/// also exposes for its macro buttons (a gaming mouse: Razer Viper Mini = if0 mouse, if2 keyboard). A keyboard's first
/// HID interface is the boot keyboard (Anne Pro 2: if0 keyboard, then consumer/mouse/joystick interfaces), and so is
/// a combo receiver's that lists its keyboard first. `node` is the event node's real path under `sys`; anything
/// unreadable is "not a mouse", so the device still counts.
fn usb_mouse_first(node: &Path, sys: &Path) -> bool {
    let read = |p: &Path, f: &str| {
        std::fs::read_to_string(p.join(f))
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
    };
    let Some(intf) = node
        .ancestors()
        .take_while(|a| a.starts_with(sys))
        .find(|a| a.join("bInterfaceClass").is_file())
    else {
        return false;
    };
    let Some(Ok(entries)) = intf.parent().map(std::fs::read_dir) else {
        return false;
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|d| read(d, "bInterfaceClass").as_deref() == Some("03"))
        .filter_map(|d| {
            Some((
                u8::from_str_radix(&read(&d, "bInterfaceNumber")?, 16).ok()?,
                read(&d, "bInterfaceProtocol")?,
            ))
        })
        .min_by_key(|(n, _)| *n)
        .is_some_and(|(_, proto)| proto == "02")
}
/// Some(true): a typing keyboard is attached; Some(false): none; None: the inventory could not be read whole
/// (unknown is never taken as "no keyboard"). `sys` is the sysfs mount (/sys; a fixture tree in tests). USB devices in
/// `ignore` ([keybindings.global.controller.osk].ignore_keyboards) and mice with keyboard interfaces never count.
pub fn physical_keyboard(
    seat: &str,
    sys: &Path,
    udev: &Path,
    ignore: &[(u16, u16)],
) -> Option<bool> {
    let inputs = sys.join("class/input");
    let sys = std::fs::canonicalize(sys).ok()?;
    if !inputs.is_dir() || !udev.is_dir() {
        return None;
    }
    let mut events = 0;
    let mut incomplete = false;
    for entry in std::fs::read_dir(&inputs).ok()? {
        let Ok(entry) = entry else {
            incomplete = true;
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name
            .strip_prefix("event")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        events += 1;
        let p = entry.path();
        let one = || -> Result<bool, ()> {
            let node = std::fs::canonicalize(&p).map_err(|_| ())?;
            let real = format!(
                "/sys/{}",
                node.strip_prefix(&sys).map_err(|_| ())?.to_string_lossy()
            );
            let bus = std::fs::read_to_string(p.join("device/id/bustype"))
                .map_err(|_| ())?
                .trim()
                .to_ascii_lowercase();
            if VIRTUAL_BUS.contains(&bus.as_str())
                || real.starts_with("/sys/devices/virtual/input/")
            {
                return Ok(false);
            }
            let devnum = std::fs::read_to_string(p.join("dev")).map_err(|_| ())?;
            let devnum = devnum.trim();
            let ok = devnum.split_once(':').is_some_and(|(a, b)| {
                [a, b]
                    .iter()
                    .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            });
            if !ok {
                return Err(());
            }
            let props = udev_props(
                &std::fs::read_to_string(udev.join(format!("c{devnum}"))).map_err(|_| ())?,
            );
            if !keyboard_candidate(&real, &bus, &props, seat) {
                return Ok(false);
            }
            if bus == "0003" {
                let id = |f: &str| std::fs::read_to_string(p.join("device/id").join(f)).ok();
                let usb = id("vendor")
                    .zip(id("product"))
                    .and_then(|(v, d)| usb_id(&format!("{}:{}", v.trim(), d.trim())));
                if usb.is_some_and(|u| ignore.contains(&u)) || usb_mouse_first(&node, &sys) {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        match one() {
            Ok(true) => return Some(true),
            Ok(false) => {}
            Err(()) => incomplete = true,
        }
    }
    (events > 0 && !incomplete).then_some(false)
}
/// This user's graphical session is the active one on its seat (logind runtime state; no process spawned).
pub fn local_graphical() -> bool {
    crate::runtime::seat_view(Path::new("/run/systemd"), own_uid()).seat
        == crate::runtime::Seat::Graphical
}

// --- serve: the Wayland side --------------------------------------------------------------------------------------

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2,
    zwp_input_method_v2::{self, ZwpInputMethodV2},
};

struct Wl {
    im_state: ImState,
    im: Option<ZwpInputMethodV2>,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Wl {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for Wl {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwpInputMethodManagerV2, ()> for Wl {
    fn event(
        _: &mut Self,
        _: &ZwpInputMethodManagerV2,
        _: <ZwpInputMethodManagerV2 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
fn wenum<T: Into<u32>>(v: WEnum<T>) -> u32 {
    match v {
        WEnum::Value(t) => t.into(),
        WEnum::Unknown(u) => u,
    }
}
impl Dispatch<ZwpInputMethodV2, ()> for Wl {
    fn event(
        state: &mut Self,
        proxy: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.im.as_ref() != Some(proxy) {
            return;
        }
        use zwp_input_method_v2::Event as E;
        match event {
            E::Activate => state.im_state.activate(),
            E::Deactivate => state.im_state.deactivate(),
            E::ContentType { hint, purpose } => {
                state.im_state.content_type(wenum(hint), wenum(purpose))
            }
            E::Done => state.im_state.done(),
            E::Unavailable => state.im_state.unavailable(),
            // surrounding_text and text_change_cause: the keyboard needs neither; the text is dropped unread.
            _ => {}
        }
    }
}

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn on_stop(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

/// How the bridge behaves; serve reads the rest from its environment (WAYLAND_DISPLAY, XDG_SEAT).
pub struct ServeOptions {
    pub socket: PathBuf,
    /// How often the seat and the keyboard inventory are re-read (hotplug).
    pub recheck: Duration,
    /// How long after `unavailable` a new input method is requested.
    pub retry: Duration,
    /// USB ids that never count as a typing keyboard ([desktop.dock.osk].ignore_keyboards).
    pub ignore_keyboards: Vec<(u16, u16)>,
}

fn bind_socket(path: &Path) -> Result<UnixListener, String> {
    let dir = path.parent().ok_or("socket has no directory")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let meta = std::fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.uid() != own_uid() || meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} is not a private directory of this user",
            dir.display()
        ));
    }
    if std::fs::symlink_metadata(path).is_ok() {
        // A shell restart starts the new bridge while the old one is still exiting (it goes on its parent's death):
        // give it a moment before calling the seat taken.
        let deadline = Instant::now() + Duration::from_secs(2);
        while UnixStream::connect(path).is_ok() {
            if Instant::now() >= deadline {
                return Err(format!(
                    "another keyboard bridge answers on {}",
                    path.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if std::fs::symlink_metadata(path).is_ok() {
            std::fs::remove_file(path).map_err(|e| format!("stale {}: {e}", path.display()))?;
        }
    }
    let listener = UnixListener::bind(path).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(listener)
}

fn emit(line: &serde_json::Value) -> bool {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").and_then(|_| out.flush()).is_ok()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Msg {
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    visible: Option<bool>,
    #[serde(default)]
    navigation: Option<bool>,
    #[serde(default)]
    voice: Option<VoiceRequest>,
}

// Dictation is scoped to this IM activation. Only the private child pipe carries
// results. A keyboard message can request insertion but cannot supply the text.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct VoiceRequest {
    action: String,
    generation: u32,
    epoch: u32,
    id: u32,
    // Only a deliberate Mic activation includes a PipeWire id and serial.
    #[serde(default)]
    source: Option<(u32, u64)>,
}

struct Dictation {
    child: std::process::Child,
    events: std::sync::mpsc::Receiver<serde_json::Value>,
    target: VoiceRequest,
    heartbeat: Instant,
    inserting: bool,
}

impl Drop for Dictation {
    fn drop(&mut self) {
        // The helper and its recorder are a private process group. The child
        // hasn't been reaped, so this group id cannot have been recycled.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

impl Dictation {
    fn open(target: VoiceRequest, wayland: RawFd) -> std::io::Result<Self> {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        // The user service can lack XDG_SESSION_ID. Bind to the compositor
        // on this very connection, never to an arbitrary session of our UID.
        let compositor = peer_credentials(wayland)
            .filter(|cred| cred.uid == own_uid() && cred.pid > 0)
            .ok_or(std::io::ErrorKind::PermissionDenied)?;
        let (node, serial) = target
            .source
            .filter(|(node, serial)| *node > 0 && *serial > 0)
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let mut child = Command::new("/usr/libexec/mios/mios-agent-relay")
            .env("MIOS_OSK_SOURCE", format!("{node}:{serial}"))
            .env("MIOS_OSK_COMPOSITOR_PID", compositor.pid.to_string())
            .args(["run", "mios-audio-stream", "dictate"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, events) = std::sync::mpsc::sync_channel(8);
        let job = Self {
            child,
            events,
            target,
            heartbeat: Instant::now(),
            inserting: false,
        };
        std::thread::Builder::new().spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(event) = serde_json::from_str(&line) else {
                    break;
                };
                if tx.send(event).is_err() {
                    break;
                }
            }
        })?;
        Ok(job)
    }

    fn valid(&self, im: &ImState, routing: &Routing) -> bool {
        self.heartbeat.elapsed() < Duration::from_secs(1) && self.target.allowed(im, routing)
    }

    fn command(&mut self, request: VoiceRequest) -> bool {
        if request.id != self.target.id
            || request.generation != self.target.generation
            || request.epoch != self.target.epoch
        {
            return false;
        }
        match request.action.as_str() {
            "keep" => self.heartbeat = Instant::now(),
            "stop" => {}
            "insert" if !self.inserting => self.inserting = true,
            _ => return false,
        }
        self.child
            .stdin
            .as_mut()
            .is_some_and(|pipe| writeln!(pipe, "{}", request.action).is_ok())
    }
}

impl VoiceRequest {
    fn allowed(&self, im: &ImState, routing: &Routing) -> bool {
        self.matches_target(im, routing) && local_graphical()
    }

    fn matches_target(&self, im: &ImState, routing: &Routing) -> bool {
        routing.visible
            && routing.local
            && im.available
            && im.active
            && (im.hint, im.purpose) == (im.pending_hint, im.pending_purpose)
            && im.pending_active.is_none()
            && !im.sensitive()
            && self.generation == im.activation_generation
            && self.epoch == im.voice_epoch
            && self.id != 0
    }
}

fn end_voice(voice: &mut Option<Dictation>) {
    if let Some(job) = voice.take() {
        let id = job.target.id;
        drop(job);
        emit(&serde_json::json!({"type":"voice", "id":id, "state":"closed"}));
    }
}

/// The bridge. It exits 0 when its keyboard closes stdin (the shell stopped it) or on SIGTERM/SIGINT/SIGHUP.
pub fn serve(opt: ServeOptions) -> Result<(), String> {
    // SAFETY: geteuid has no memory/ownership effects.
    if unsafe { libc::geteuid() } == 0 {
        return Err("the keyboard bridge runs as the desktop user".into());
    }
    // SAFETY: plain signal dispositions and the parent-death signal; the handler only stores an atomic.
    unsafe {
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(sig, on_stop as *const () as usize);
        }
        libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGTERM as libc::c_ulong,
            0,
            0,
            0,
        );
    }
    let seat = std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".into());
    if !seat.starts_with("seat")
        || !seat
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("XDG_SEAT is not a seat name".into());
    }
    let conn = Connection::connect_to_env().map_err(|e| format!("wayland: {e}"))?;
    let (globals, mut queue): (_, EventQueue<Wl>) =
        registry_queue_init(&conn).map_err(|e| format!("wayland registry: {e}"))?;
    let qh = queue.handle();
    let wl_seat: wl_seat::WlSeat = globals
        .bind(&qh, 1..=1, ())
        .map_err(|e| format!("wl_seat: {e}"))?;
    let manager: Option<ZwpInputMethodManagerV2> = globals.bind(&qh, 1..=1, ()).ok();
    let mut wl = Wl {
        im_state: ImState::default(),
        im: manager
            .as_ref()
            .map(|m| m.get_input_method(&wl_seat, &qh, ())),
    };
    if manager.is_none() {
        wl.im_state.unavailable();
    }
    let listener = bind_socket(&opt.socket)?;
    let socket_ino = std::fs::metadata(&opt.socket).map(|m| m.ino()).ok();
    let mut routing = Routing::default();
    let mut last = String::new();
    let mut recheck_at = Instant::now();
    let mut unavailable_at: Option<Instant> = None;
    let mut voice: Option<Dictation> = None;
    let mut stdin_buf: Vec<u8> = Vec::new();
    let stdin_fd = std::io::stdin().as_raw_fd();
    let result = loop {
        if STOP.load(Ordering::SeqCst) {
            break Ok(());
        }
        if let Err(e) = queue.dispatch_pending(&mut wl) {
            break Err(format!("wayland: {e}"));
        }
        // Another input method held the seat: ask again later (it may have exited).
        if !wl.im_state.available {
            if let Some(m) = &manager {
                let since = *unavailable_at.get_or_insert_with(Instant::now);
                if since.elapsed() >= opt.retry {
                    if let Some(old) = wl.im.take() {
                        old.destroy();
                    }
                    wl.im_state = ImState {
                        serial: 0,
                        activation_generation: wl.im_state.activation_generation,
                        ..ImState::default()
                    };
                    wl.im = Some(m.get_input_method(&wl_seat, &qh, ()));
                    unavailable_at = None;
                }
            }
        } else {
            unavailable_at = None;
        }
        if recheck_at <= Instant::now() {
            routing.local = local_graphical();
            routing.physical_keyboard = physical_keyboard(
                &seat,
                Path::new("/sys"),
                Path::new("/run/udev/data"),
                &opt.ignore_keyboards,
            );
            recheck_at = Instant::now() + opt.recheck;
        }
        routing.im = wl.im_state.clone();
        if voice
            .as_ref()
            .is_some_and(|v| !v.valid(&wl.im_state, &routing))
        {
            end_voice(&mut voice);
        }
        let state = routing.state_json().to_string();
        if state != last {
            if !emit(&routing.state_json()) {
                break Ok(());
            }
            // The journal keeps each transition (flags and the field's purpose only, never its text), so a keyboard that
            // did not open can be traced to the input method, the seat, the keyboard check or the shell.
            eprintln!("mios-inputd osk: {state}");
            last = state;
        }
        if let Err(e) = conn.flush() {
            break Err(format!("wayland: {e}"));
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let wl_fd = guard.connection_fd().as_raw_fd();
        let mut fds = [
            libc::pollfd {
                fd: wl_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: stdin_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: listener.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let wait = recheck_at
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(if voice.is_some() {
                40
            } else {
                500
            }))
            .as_millis() as libc::c_int;
        // SAFETY: fds is a valid array of 3 pollfd for the duration of the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 3, wait.max(1)) };
        if n < 0 {
            drop(guard);
            continue; // EINTR: STOP is checked at the top
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0 {
            if let Err(e) = guard.read() {
                if !matches!(&e, wayland_client::backend::WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
                {
                    break Err(format!("wayland: {e}"));
                }
            }
        } else {
            drop(guard);
        }
        // A focus/sensitivity update can arrive in the same poll as Record or Insert.
        if let Err(e) = queue.dispatch_pending(&mut wl) {
            break Err(format!("wayland: {e}"));
        }
        if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let mut chunk = [0u8; 4096];
            // SAFETY: chunk is valid for writes of its length.
            let got = unsafe { libc::read(stdin_fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if got == 0 {
                break Ok(()); // the keyboard closed stdin: the shell stopped the bridge
            }
            if got > 0 {
                stdin_buf.extend_from_slice(&chunk[..got as usize]);
                while let Some(nl) = stdin_buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = stdin_buf.drain(..=nl).collect();
                    let Ok(msg) = serde_json::from_slice::<Msg>(&line) else {
                        continue;
                    };
                    if let Some(v) = msg.visible {
                        routing.visible = v;
                        if !v {
                            routing.navigation = false;
                        }
                    }
                    if let Some(v) = msg.navigation {
                        routing.navigation = v && routing.visible;
                    }
                    if let Some(req) = msg.voice {
                        if req.action == "record" {
                            end_voice(&mut voice);
                            let id = req.id;
                            if req.allowed(&wl.im_state, &routing) {
                                voice = Dictation::open(req, wl_fd).ok();
                            }
                            if voice.is_none() {
                                emit(
                                    &serde_json::json!({"type":"voice", "id":id, "state":"closed"}),
                                );
                            }
                        } else if let Some(job) = voice.as_mut() {
                            if !job.valid(&wl.im_state, &routing) || !job.command(req) {
                                end_voice(&mut voice);
                            }
                        }
                        continue;
                    }
                    if !routing.visible || msg.commit.is_some() {
                        end_voice(&mut voice);
                    }
                    if let (Some(text), Some(im)) = (msg.commit, wl.im.as_ref()) {
                        if wl.im_state.available && wl.im_state.active && committable(&text) {
                            im.commit_string(text);
                            im.commit(wl.im_state.serial);
                        }
                    }
                }
                if stdin_buf.len() > 8192 {
                    stdin_buf.clear(); // a line this long is no keyboard message
                }
            }
        }
        if let Some(job) = voice.as_mut() {
            use std::sync::mpsc::TryRecvError;
            if !job.valid(&wl.im_state, &routing) {
                end_voice(&mut voice);
            } else {
                match job.events.try_recv() {
                    Ok(event) if event["state"] == "commit" => {
                        // Drain compositor changes before every immutable chunk.
                        // A partial result can never reach this path.
                        if let Err(e) = queue.roundtrip(&mut wl) {
                            break Err(format!("wayland: {e}"));
                        }
                        let mut keep_recording = false;
                        if std::mem::take(&mut job.inserting) && job.valid(&wl.im_state, &routing) {
                            if let (Some(text), Some(im)) = (event["text"].as_str(), wl.im.as_ref())
                            {
                                if committable(text) {
                                    im.commit_string(text.to_owned());
                                    im.commit(wl.im_state.serial);
                                    keep_recording = event["more"].as_bool() == Some(true);
                                }
                            }
                        }
                        if !keep_recording {
                            end_voice(&mut voice);
                        }
                    }
                    Ok(mut event) if event.is_object() => {
                        event["type"] = "voice".into();
                        event["id"] = job.target.id.into();
                        if !emit(&event) {
                            break Ok(());
                        }
                    }
                    Err(TryRecvError::Empty) => {}
                    _ => end_voice(&mut voice),
                }
            }
        }
        if fds[2].revents & libc::POLLIN != 0 {
            while let Ok((mut stream, _)) = listener.accept() {
                if peer_uid(stream.as_raw_fd()) != Some(own_uid()) {
                    continue;
                }
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                let mut buf = [0u8; 64];
                let mut n = 0;
                while n < buf.len() {
                    match stream.read(&mut buf[n..]) {
                        Ok(0) | Err(_) => break,
                        Ok(k) => {
                            n += k;
                            if buf[..n].contains(&b'\n') {
                                break;
                            }
                        }
                    }
                }
                let Some((control, pressed)) =
                    std::str::from_utf8(&buf[..n]).ok().and_then(parse_request)
                else {
                    let _ = stream.write_all(PASS);
                    continue;
                };
                // A release always reaches the keyboard (it stops a repeat); a press only while routed.
                let routed = !pressed || routing.routed();
                if routed {
                    emit(
                        &serde_json::json!({"type": "control", "control": control.name(), "pressed": pressed}),
                    );
                }
                let _ = stream.write_all(if routed { ROUTED } else { PASS });
            }
        }
    };
    if std::fs::metadata(&opt.socket).map(|m| m.ino()).ok() == socket_ino {
        let _ = std::fs::remove_file(&opt.socket);
    }
    if let Some(im) = wl.im.take() {
        im.destroy();
        let _ = conn.flush();
    }
    result
}

/// `mios-inputd osk check`: what serve would decide about the seat and the keyboard inventory, without Wayland.
pub fn check(ignore_keyboards: &[(u16, u16)]) -> serde_json::Value {
    let seat = std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".into());
    serde_json::json!({
        "seat": seat,
        "local_graphical": local_graphical(),
        "physical_keyboard": physical_keyboard(&seat, Path::new("/sys"), Path::new("/run/udev/data"), ignore_keyboards),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controls() -> BTreeMap<u16, Control> {
        control_map(
            &[
                ("BTN_DPAD_UP", "up"),
                ("BTN_DPAD_DOWN", "down"),
                ("BTN_DPAD_LEFT", "left"),
                ("BTN_DPAD_RIGHT", "right"),
                ("BTN_SOUTH", "activate"),
                ("BTN_EAST", "close"),
            ]
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect(),
        )
    }

    #[test]
    fn requests_round_trip_and_refuse_anything_else() {
        for c in Control::ALL {
            for p in [true, false] {
                assert_eq!(parse_request(&request_line(c, p)), Some((c, p)));
            }
        }
        for bad in [
            "",
            "press",
            "press  up",
            "hold up\n",
            "press UP\n",
            "press up extra\n",
        ] {
            assert_eq!(parse_request(bad), None, "{bad:?}");
        }
    }

    /// Positive: a routed d-pad press and its release go to the keyboard; the router sees neither. Negative control:
    /// with the bridge saying no (or the pad not eligible) the router gets every event unchanged.
    #[test]
    fn a_taken_press_takes_its_release_and_nothing_else() {
        let map = controls();
        let mut asked = vec![];
        let mut yes = |c: Control, p: bool| {
            asked.push((c, p));
            true
        };
        let mut r = PadRoute::default();
        assert_eq!(
            r.filter(EV_KEY, BTN_DPAD_UP, 1, true, &map, &mut yes),
            Filtered::Taken
        );
        assert!(r.holding());
        assert_eq!(
            r.filter(EV_KEY, BTN_DPAD_UP, 2, true, &map, &mut yes),
            Filtered::Taken
        );
        assert_eq!(
            r.filter(EV_KEY, BTN_DPAD_UP, 0, true, &map, &mut yes),
            Filtered::Taken
        );
        assert!(!r.holding());
        // a button with no control never asks
        assert_eq!(
            r.filter(EV_KEY, 0x13b, 1, true, &map, &mut yes),
            Filtered::Pass
        );
        assert_eq!(asked, vec![(Control::Up, true), (Control::Up, false)]);

        let mut no = |_: Control, _: bool| false;
        let mut r = PadRoute::default();
        assert_eq!(
            r.filter(EV_KEY, BTN_DPAD_UP, 1, true, &map, &mut no),
            Filtered::Pass
        );
        assert_eq!(
            r.filter(EV_KEY, BTN_DPAD_UP, 0, true, &map, &mut no),
            Filtered::Pass
        );
        let mut never = |_: Control, _: bool| -> bool { panic!("an ineligible pad must not ask") };
        assert_eq!(
            r.filter(EV_KEY, 0x130, 1, false, &map, &mut never),
            Filtered::Pass
        );
        assert_eq!(
            r.filter(EV_KEY, 0x130, 0, false, &map, &mut never),
            Filtered::Pass
        );
    }

    /// A press the router saw before the keyboard opened keeps its release with the router (no stuck key there).
    #[test]
    fn a_press_the_router_saw_releases_to_the_router() {
        let map = controls();
        let mut r = PadRoute::default();
        let mut no = |_: Control, _: bool| false;
        assert_eq!(
            r.filter(EV_KEY, 0x130, 1, true, &map, &mut no),
            Filtered::Pass
        );
        let mut yes = |_: Control, _: bool| true;
        assert_eq!(
            r.filter(EV_KEY, 0x130, 0, true, &map, &mut yes),
            Filtered::Pass
        );
    }

    /// HAT pads (DualSense, xpad): directions fold into the d-pad controls; the router never holds a direction it
    /// did not see pressed, and a direction it saw is released to it when the keyboard takes the next one.
    #[test]
    fn hat_directions_follow_the_same_ownership() {
        let map = controls();
        let mut asked = vec![];
        let mut yes = |c: Control, p: bool| {
            asked.push((c, p));
            true
        };
        let mut r = PadRoute::default();
        assert_eq!(
            r.filter(EV_ABS, 17, -1, true, &map, &mut yes),
            Filtered::Taken
        );
        assert_eq!(
            r.filter(EV_ABS, 17, 1, true, &map, &mut yes),
            Filtered::Taken
        );
        assert_eq!(
            r.filter(EV_ABS, 17, 0, true, &map, &mut yes),
            Filtered::Taken
        );
        assert_eq!(
            asked,
            vec![
                (Control::Up, true),
                (Control::Up, false),
                (Control::Down, true),
                (Control::Down, false)
            ]
        );
        assert!(!r.holding());

        // the router saw LEFT (keyboard closed), then the keyboard takes RIGHT: the router gets its release
        let mut r = PadRoute::default();
        let mut no = |_: Control, _: bool| false;
        assert_eq!(
            r.filter(EV_ABS, 16, -1, true, &map, &mut no),
            Filtered::Pass
        );
        let mut yes = |_: Control, _: bool| true;
        assert_eq!(
            r.filter(EV_ABS, 16, 1, true, &map, &mut yes),
            Filtered::PassAs(0)
        );
        assert_eq!(
            r.filter(EV_ABS, 16, 0, true, &map, &mut yes),
            Filtered::Taken
        );

        // the keyboard took UP, then closed before DOWN: the router (still centred) gets DOWN as is
        let mut r = PadRoute::default();
        assert_eq!(
            r.filter(EV_ABS, 17, -1, true, &map, &mut yes),
            Filtered::Taken
        );
        let mut no = |_: Control, _: bool| false;
        assert_eq!(r.filter(EV_ABS, 17, 1, true, &map, &mut no), Filtered::Pass);
        assert_eq!(r.filter(EV_ABS, 17, 0, true, &map, &mut no), Filtered::Pass);
    }

    #[test]
    fn release_all_hands_back_every_held_input() {
        let map = controls();
        let mut yes = |_: Control, _: bool| true;
        let mut r = PadRoute::default();
        r.filter(EV_KEY, 0x130, 1, true, &map, &mut yes);
        r.filter(EV_ABS, 16, 1, true, &map, &mut yes);
        let mut released = vec![];
        r.release_all(&map, &mut |c, p| {
            released.push((c, p));
            true
        });
        released.sort();
        assert_eq!(
            released,
            vec![(Control::Right, false), (Control::Activate, false)]
        );
        assert!(!r.holding());
    }

    /// zwp_input_method_v2: nothing applies before done; activate resets the content type; unavailable clears all.
    #[test]
    fn input_method_state_is_double_buffered() {
        let mut s = ImState::default();
        s.activate();
        s.content_type(0x80, 8);
        assert!(!s.active);
        s.done();
        assert!(s.active && s.purpose == 8 && s.sensitive() && s.serial == 1);
        s.activate();
        s.done();
        assert!(s.active && s.purpose == 0 && !s.sensitive());
        let route = Routing {
            visible: true,
            local: true,
            ..Routing::default()
        };
        let voice = VoiceRequest {
            action: "record".into(),
            source: Some((12, 81)),
            generation: s.activation_generation,
            epoch: s.voice_epoch,
            id: 1,
        };
        assert!(voice.matches_target(&s, &route));
        let mut changed = s.clone();
        changed.content_type(HINT_HIDDEN_TEXT, 0);
        assert!(!voice.matches_target(&changed, &route));
        changed.done();
        changed.content_type(0, 0);
        changed.done();
        assert!(!voice.matches_target(&changed, &route));
        changed = s.clone();
        changed.deactivate();
        assert!(!voice.matches_target(&changed, &route));
        changed.activate();
        changed.done();
        assert!(!voice.matches_target(&changed, &route));
        s.content_type(0, 5);
        s.done();
        assert_eq!(purpose_name(s.purpose), "url");
        s.deactivate();
        s.done();
        assert!(!s.active && s.purpose == 0 && s.serial == 4);
        s.activate();
        s.done();
        s.unavailable();
        assert!(!s.available && !s.active && s.serial == 5);
        let r = Routing {
            im: s,
            visible: true,
            navigation: false,
            local: true,
            physical_keyboard: Some(false),
        };
        assert!(!r.routed());
    }

    #[test]
    fn routing_needs_focus_visibility_and_the_local_seat() {
        let mut im = ImState::default();
        im.activate();
        im.done();
        let full = Routing {
            im: im.clone(),
            visible: true,
            navigation: false,
            local: true,
            physical_keyboard: Some(true),
        };
        assert!(full.routed());
        for r in [
            Routing {
                visible: false,
                ..full.clone()
            },
            Routing {
                local: false,
                ..full.clone()
            },
            Routing {
                im: ImState::default(),
                ..full.clone()
            },
        ] {
            assert!(!r.routed());
        }
        let j = full.state_json();
        assert_eq!(j["type"], "state");
        assert_eq!(j["purpose"], "normal");
        assert_eq!(j["routed"], true);
        let manual = Routing {
            im: ImState::default(),
            navigation: true,
            ..full.clone()
        };
        assert!(manual.routed());
        assert!(!Routing {
            local: false,
            ..manual.clone()
        }
        .routed());
        assert!(!Routing {
            visible: false,
            ..manual.clone()
        }
        .routed());
        assert!(!Routing {
            navigation: false,
            ..manual
        }
        .routed());
    }

    #[test]
    fn only_printable_text_is_committed() {
        assert!(committable("a") && committable("é") && committable(" "));
        assert!(committable(&"é".repeat(128)) && !committable(&"é".repeat(129)));
        assert!(
            !committable("")
                && !committable("\n")
                && !committable("a\u{7f}")
                && !committable(&"x".repeat(257))
        );
    }

    fn props(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn keyboard_candidates_are_real_typing_keyboards_on_the_seat() {
        let kb = props(&[("ID_INPUT_KEYBOARD", "1")]);
        let usb = "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-1/1-1:1.0/0003:046D:C31C.0001/input/input5/event5";
        assert!(keyboard_candidate(usb, "0003", &kb, "seat0"));
        // another seat, not a keyboard, virtual and CEC buses, uinput
        assert!(!keyboard_candidate(
            usb,
            "0003",
            &props(&[("ID_INPUT_KEYBOARD", "1"), ("ID_SEAT", "seat1")]),
            "seat0"
        ));
        assert!(!keyboard_candidate(
            usb,
            "0003",
            &props(&[("ID_INPUT_KEY", "1")]),
            "seat0"
        ));
        assert!(!keyboard_candidate(usb, "0006", &kb, "seat0"));
        assert!(!keyboard_candidate(usb, "001e", &kb, "seat0"));
        assert!(!keyboard_candidate(
            "/sys/devices/virtual/input/input9/event9",
            "0003",
            &kb,
            "seat0"
        ));
        // Bluetooth through UHID counts; other virtual misc devices do not
        let bt = props(&[("ID_INPUT_KEYBOARD", "1"), ("ID_BUS", "bluetooth")]);
        let uhid = "/sys/devices/virtual/misc/uhid/0005:05AC:0267.0004/input/input12/event12";
        assert!(keyboard_candidate(uhid, "0005", &bt, "seat0"));
        assert!(!keyboard_candidate(uhid, "0003", &bt, "seat0"));
        assert!(!keyboard_candidate(uhid, "0005", &kb, "seat0"));
    }

    /// b550's inventory (read 2026-12-22): the Razer Viper Mini's two keyboard interfaces (if1, if2; if0 is the boot
    /// mouse) and the NanoKVM Pro's emulated keyboard (3346:1009, listed in ignore_keyboards) are not typing
    /// keyboards; the Anne Pro 2 (if0 boot keyboard, plus consumer, mouse and joystick interfaces) is. Without the
    /// ignore list the NanoKVM counts, as any real USB keyboard would.
    #[test]
    fn a_gaming_mouse_and_an_ignored_kvm_are_not_typing_keyboards() {
        let t = tempfile::tempdir().unwrap();
        let sys = t.path().join("sys");
        let inputs = sys.join("class/input");
        let udev = t.path().join("udev");
        std::fs::create_dir_all(&inputs).unwrap();
        std::fs::create_dir_all(&udev).unwrap();
        let usb = sys.join("devices/pci0000:00/usb1");
        let kb = "E:ID_INPUT_KEYBOARD=1\nE:ID_INPUT_KEY=1\n";
        let mut n = 0;
        // (device, vid, pid, interfaces as (number, protocol), keyboard event nodes on interfaces)
        let mut device =
            |dev: &str, vid: &str, pid: &str, intfs: &[(&str, &str)], kbd_on: &[&str]| {
                for (num, proto) in intfs {
                    let i = usb.join(dev).join(format!(
                        "{dev}:1.{}",
                        num.trim_start_matches('0').parse::<u8>().unwrap_or(0)
                    ));
                    std::fs::create_dir_all(&i).unwrap();
                    for (f, v) in [
                        ("bInterfaceClass", "03"),
                        ("bInterfaceNumber", *num),
                        ("bInterfaceProtocol", *proto),
                    ] {
                        std::fs::write(i.join(f), format!("{v}\n")).unwrap();
                    }
                }
                for num in kbd_on {
                    n += 1;
                    let i = usb.join(dev).join(format!(
                        "{dev}:1.{}",
                        num.trim_start_matches('0').parse::<u8>().unwrap_or(0)
                    ));
                    let node = i.join(format!("0003:{vid}:{pid}.000{n}/input/input{n}/event{n}"));
                    std::fs::create_dir_all(node.join("device/id")).unwrap();
                    for (f, v) in [("bustype", "0003"), ("vendor", vid), ("product", pid)] {
                        std::fs::write(node.join("device/id").join(f), format!("{v}\n")).unwrap();
                    }
                    std::fs::write(node.join("dev"), format!("13:{}\n", 63 + n)).unwrap();
                    std::fs::write(udev.join(format!("c13:{}", 63 + n)), kb).unwrap();
                    std::os::unix::fs::symlink(&node, inputs.join(format!("event{n}"))).unwrap();
                }
            };
        let kvm = [(0x3346, 0x1009)];
        device(
            "1-1",
            "1532",
            "009f",
            &[("00", "02"), ("01", "00"), ("02", "01")],
            &["01", "02"],
        );
        assert_eq!(
            physical_keyboard("seat0", &sys, &udev, &kvm),
            Some(false),
            "a mouse's macro keyboards"
        );
        device(
            "1-10.4",
            "3346",
            "1009",
            &[("02", "01"), ("03", "02"), ("04", "02")],
            &["02"],
        );
        assert_eq!(
            physical_keyboard("seat0", &sys, &udev, &kvm),
            Some(false),
            "the listed KVM"
        );
        assert_eq!(
            physical_keyboard("seat0", &sys, &udev, &[]),
            Some(true),
            "an unlisted KVM is a keyboard"
        );
        device(
            "1-6.3",
            "04d9",
            "a293",
            &[("00", "01"), ("01", "00"), ("02", "00"), ("03", "00")],
            &["00", "02"],
        );
        assert_eq!(
            physical_keyboard("seat0", &sys, &udev, &kvm),
            Some(true),
            "the Anne Pro 2"
        );
        assert_eq!(usb_id("3346:1009"), Some((0x3346, 0x1009)));
        for bad in ["3346-1009", "346:1009", "3346:10090", "zzzz:1009", ""] {
            assert_eq!(usb_id(bad), None, "{bad}");
        }
    }

    /// The inventory: a uinput keyboard (mios-vctl-keyboard) and a CEC remote never count; a USB keyboard does; an
    /// unreadable udev record makes the answer unknown, never "no keyboard".
    #[test]
    fn physical_keyboard_reads_sysfs_and_udev() {
        let t = tempfile::tempdir().unwrap();
        let devices = t.path().join("sys/devices");
        let inputs = t.path().join("sys/class/input");
        let udev = t.path().join("run/udev/data");
        std::fs::create_dir_all(&inputs).unwrap();
        std::fs::create_dir_all(&udev).unwrap();
        let mut n = 0;
        let mut add = |dir: &str, bus: &str, props: Option<&str>| {
            n += 1;
            let node = devices.join(dir).join(format!("event{n}"));
            std::fs::create_dir_all(node.join("device/id")).unwrap();
            std::fs::write(node.join("device/id/bustype"), format!("{bus}\n")).unwrap();
            std::fs::write(node.join("dev"), format!("13:{}\n", 63 + n)).unwrap();
            if let Some(p) = props {
                std::fs::write(udev.join(format!("c13:{}", 63 + n)), p).unwrap();
            }
            std::os::unix::fs::symlink(&node, inputs.join(format!("event{n}"))).unwrap();
        };
        add(
            "virtual/input/input1",
            "0006",
            Some("E:ID_INPUT_KEYBOARD=1\n"),
        );
        add(
            "platform/cec/input2",
            "001e",
            Some("E:ID_INPUT_KEYBOARD=1\n"),
        );
        add(
            "pci0000:00/usb1/1-2/input3",
            "0003",
            Some("E:ID_INPUT_JOYSTICK=1\n"),
        );
        let sys = t.path().join("sys");
        assert_eq!(physical_keyboard("seat0", &sys, &udev, &[]), Some(false));
        add("pci0000:00/usb1/1-3/input4", "0003", None);
        assert_eq!(physical_keyboard("seat0", &sys, &udev, &[]), None);
        add(
            "pci0000:00/usb1/1-4/input5",
            "0003",
            Some("E:ID_INPUT_KEYBOARD=1\nE:ID_SEAT=seat0\n"),
        );
        assert_eq!(physical_keyboard("seat0", &sys, &udev, &[]), Some(true));
        assert_eq!(
            physical_keyboard("seat0", &t.path().join("missing"), &udev, &[]),
            None
        );
    }

    /// The bridge's socket answers only "routed" for a routed press; the client reads anything else as no.
    #[test]
    fn the_client_reads_only_routed_as_yes() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("osk.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            for reply in [ROUTED, PASS, b"routedx\n".as_slice()] {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0u8; 32];
                let n = s.read(&mut buf).unwrap();
                assert_eq!(
                    parse_request(std::str::from_utf8(&buf[..n]).unwrap()),
                    Some((Control::Left, true))
                );
                s.write_all(reply).unwrap();
            }
        });
        let t50 = Duration::from_millis(500);
        assert!(request(&path, Control::Left, true, t50));
        assert!(!request(&path, Control::Left, true, t50));
        assert!(!request(&path, Control::Left, true, t50));
        server.join().unwrap();
        assert!(!request(
            &t.path().join("none.sock"),
            Control::Left,
            true,
            t50
        ));
    }
}
