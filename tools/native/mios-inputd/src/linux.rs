// AI-hint: Linux evdev/uinput file-descriptor ownership, which evdev nodes are controllers (refusal), each controller's stable identity (EVIOCGUNIQ/EVIOCGPHYS and the sysfs USB serial -> controller_identity), capability cloning, the virtual pointer and keyboard, and private fixture gates.
// AI-related: https://docs.kernel.org/input/uinput.html, https://docs.kernel.org/input/event-codes.html, usr/lib/udev/rules.d/71-mios-xbox-gip.rules (xbox_gip_rule_tests), usr/share/mios/mios.toml [keybindings.global.controller.teleport]
use crate::config::VIRTUAL_PREFIX;
use crate::router::{Axis, Event, EV_ABS, EV_KEY, EV_REL, EV_SYN, SYN_REPORT};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
const fn ioc(dir: u64, ty: u8, n: u8, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u64) << 16) | ((ty as u64) << 8) | n as u64) as libc::c_ulong
}
const fn read_ioctl(n: u8, size: usize) -> libc::c_ulong {
    ioc(2, b'E', n, size)
}
/// The kernel's `struct input_id` (EVIOCGID, `uinput_setup.id`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawInputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}
/// What identifies one evdev node, read once when the node is opened: its bus and ids (EVIOCGID), the driver's unique
/// id (EVIOCGUNIQ), its physical path (EVIOCGPHYS) and the serial of the USB device it sits under (sysfs). A value the
/// node does not have is empty. `controller_identity` derives the stable controller id from these.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputId {
    pub bustype: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
    pub uniq: String,
    pub phys: String,
    pub usb_serial: String,
}
impl InputId {
    fn raw(&self) -> RawInputId {
        RawInputId {
            bustype: self.bustype,
            vendor: self.vendor,
            product: self.product,
            version: self.version,
        }
    }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    time: libc::timeval,
    kind: u16,
    code: u16,
    value: i32,
}
#[repr(C)]
struct UinputSetup {
    id: RawInputId,
    name: [u8; 80],
    ff_effects_max: u32,
}
#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    padding: u16,
    info: AbsInfo,
}
fn ioctl_ptr<T>(fd: RawFd, request: libc::c_ulong, v: &mut T) -> io::Result<()> {
    // SAFETY: every caller supplies the Linux UAPI's exact initialized repr(C)
    // type/buffer; ioctl completes synchronously and retains no pointer.
    if unsafe { libc::ioctl(fd, request as _, v as *mut T) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn ioctl_int(fd: RawFd, request: libc::c_ulong, value: i32) -> io::Result<()> {
    // SAFETY: these requests take an integer, not a user pointer.
    if unsafe { libc::ioctl(fd, request as _, value) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn bitset(fd: RawFd, event: u8) -> io::Result<[u8; 128]> {
    let mut b = [0u8; 128];
    ioctl_ptr(fd, read_ioctl(0x20 + event, b.len()), &mut b)?;
    Ok(b)
}
fn codes(bits: &[u8]) -> Vec<u16> {
    (0..bits.len() * 8)
        .filter(|n| bits[n / 8] & (1 << (n % 8)) != 0)
        .map(|n| n as u16)
        .collect()
}
fn name_of(fd: RawFd) -> io::Result<String> {
    let mut b = [0u8; 256];
    ioctl_ptr(fd, read_ioctl(0x06, b.len()), &mut b)?;
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    Ok(String::from_utf8_lossy(&b[..end]).into())
}
/// EVIOCGPHYS (nr 0x07) and EVIOCGUNIQ (nr 0x08) take a buffer of this size.
const ID_STRING_LEN: usize = 256;
/// A string the node may not have (EVIOCGPHYS, EVIOCGUNIQ): the kernel answers ENOENT for none, which is empty here.
fn id_string(fd: RawFd, nr: u8) -> String {
    let mut b = [0u8; ID_STRING_LEN];
    if ioctl_ptr(fd, read_ioctl(nr, b.len()), &mut b).is_err() {
        return String::new();
    }
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into()
}
/// The serial of the USB device an evdev node sits under. The walk starts at the node's input device
/// (`<sys>/class/input/<event>/device`, resolved) and goes up its parents to the first USB device: the first
/// directory with an `idVendor` file (a USB interface such as `3-4:1.0` has none). That device's `serial` is the
/// answer; a USB device without one gives empty rather than an ancestor's, because the next serial up belongs to a hub
/// (a root hub's serial is its PCI address) and would name every pad on it alike. Empty too for a node with no USB
/// ancestor (Bluetooth, uinput) and when sysfs cannot be read. xone's gip devices sit under the USB interface the pad
/// was handed over from, so xpad's and xone's nodes for one pad reach the same USB device.
pub fn usb_serial_under(sys: &Path, event: &std::ffi::OsStr) -> String {
    let (Ok(root), Ok(mut dir)) = (
        std::fs::canonicalize(sys),
        std::fs::canonicalize(sys.join("class/input").join(event).join("device")),
    ) else {
        return String::new();
    };
    while dir.starts_with(&root) && dir != root {
        if dir.join("idVendor").is_file() {
            return std::fs::read_to_string(dir.join("serial"))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
        }
        if !dir.pop() {
            break;
        }
    }
    String::new()
}
/// How well a controller id names the pad: `strong` (a serial or the driver's unique id: the pad itself, in any port)
/// or `weak` (a physical path or event node: where it is plugged in).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IdentityStrength {
    Strong,
    Weak,
}
/// A controller's stable identity: `id` is "ctl-" and 16 lowercase hex digits, `source` the source that named it (an
/// IdentitySource name, or "port" for the event-node fallback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControllerIdentity {
    pub id: String,
    pub strength: IdentityStrength,
    pub source: &'static str,
}
/// 64-bit FNV-1a: small, stable across builds and releases, and it needs no dependency.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, b| {
        (hash ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}
/// The stable identity of one controller, from what its node reports. `sources` is
/// [keybindings.global.controller.teleport].identity_sources: the first source whose value is not blank (empty or
/// whitespace only) names the pad. When none has a value, `phys` names it (weak), and with no phys either the event
/// node does, as "port:<event path>" (weak). The id hashes "<vvvv>:<pppp>\0<source>\0<value>" (lowercase hex ids, the
/// trimmed value) with FNV-1a. The bus type is left out on purpose: xpad reports a wired pad on USB (0003) and xone on
/// BUS_VIRTUAL (0006) after the boot handover, and one pad must keep one id. Pure, so every rule is tested without
/// hardware.
pub fn controller_identity(
    vendor: u16,
    product: u16,
    uniq: &str,
    usb_serial: &str,
    phys: &str,
    event_path: &Path,
    sources: &[crate::config::IdentitySource],
) -> ControllerIdentity {
    use crate::config::IdentitySource;
    let value_of = |source: IdentitySource| {
        match source {
            IdentitySource::UsbSerial => usb_serial,
            IdentitySource::Uniq => uniq,
            IdentitySource::Phys => phys,
        }
        .trim()
    };
    let grade = |strong: bool| {
        if strong {
            IdentityStrength::Strong
        } else {
            IdentityStrength::Weak
        }
    };
    let (source, value, strength) = sources
        .iter()
        .copied()
        .find(|s| !value_of(*s).is_empty())
        .map(|s| (s.name(), value_of(s).to_owned(), grade(s.strong())))
        .or_else(|| {
            (!value_of(IdentitySource::Phys).is_empty()).then(|| {
                (
                    IdentitySource::Phys.name(),
                    value_of(IdentitySource::Phys).to_owned(),
                    IdentityStrength::Weak,
                )
            })
        })
        .unwrap_or_else(|| {
            (
                "port",
                format!("port:{}", event_path.display()),
                IdentityStrength::Weak,
            )
        });
    let hash = fnv1a64(format!("{vendor:04x}:{product:04x}\0{source}\0{value}").as_bytes());
    ControllerIdentity {
        id: format!("ctl-{hash:016x}"),
        strength,
        source,
    }
}
/// Why a node that passed the name gates is still not a controller this bridge may own, from its ids (EVIOCGID) and
/// its key and absolute-axis capabilities (EVIOCGBIT); None when it is one. Pure, so every exclusion is tested
/// without hardware.
fn refusal(id: &InputId, keys: &[u16], abs: &[u16]) -> Option<&'static str> {
    if [0x1c, 0x1e, 0x2c].iter().all(|code| keys.contains(code)) {
        return Some("typing keyboard capabilities: controller bridge must not claim keyboards");
    }
    if !keys.contains(&0x130) || !abs.contains(&0) || !abs.contains(&1) {
        return Some("not a gamepad (requires BTN_SOUTH, ABS_X/Y)");
    }
    // Digitizer buttons (BTN_TOOL_PEN..BTN_TOOL_QUADTAP: tools, BTN_TOUCH, BTN_STYLUS*) mark a tablet, pen or touch
    // node; no gamepad node has them. A Wacom pad with more than ten ExpressKeys reports BTN_A (= BTN_SOUTH) and dummy
    // ABS_X/ABS_Y, i.e. the gamepad shape, and BTN_STYLUS (the bit udev's input_id classifies tablets by).
    if keys.iter().any(|k| (0x140..=0x14f).contains(k)) {
        return Some("tablet or touch digitizer buttons (BTN_TOOL_*, BTN_TOUCH, BTN_STYLUS): not a controller");
    }
    // This keyboard's auxiliary HID interface advertises a joystick but no typing keys. Preserve the legacy daemon's
    // hardware exclusion; evdev shape and ID_INPUT_JOYSTICK alone cannot distinguish it.
    if id.vendor == 0x04d9 && id.product == 0xa293 {
        return Some("keyboard HID quirk: OBINS auxiliary joystick is not a controller");
    }
    // Steam Input's virtual gamepad ("Microsoft X-Box 360 pad N", the id SDL also keys it by) re-emits a pad Steam
    // reads: a DualSense through hidraw, whose own node this bridge routes, or this bridge's mios-vctl clone. Owning it
    // would route every press twice and starve the game Steam created it for.
    if id.vendor == 0x28de && id.product == 0x11ff {
        return Some(
            "Steam Input virtual gamepad (28de:11ff): a re-emission of a pad the bridge routes from its own node",
        );
    }
    None
}
pub struct Device {
    pub file: File,
    pub path: PathBuf,
    pub name: String,
    pub axes: BTreeMap<u16, Axis>,
    keys: Vec<u16>,
    abs: BTreeMap<u16, AbsInfo>,
    id: InputId,
    grabbed: bool,
    /// O-7 (I4): reported -> positional key codes from the matching SSOT quirks, and the inverse for the virtual pad
    /// (a captured app gets the driver's own codes back, as from the physical device).
    remap: BTreeMap<u16, u16>,
    unmap: BTreeMap<u16, u16>,
    pub quirks: Vec<String>,
}
impl Device {
    pub fn open(path: &Path, fixture_only: bool) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(path)?;
        let fd = file.as_raw_fd();
        let name = name_of(fd)?;
        if name.starts_with(VIRTUAL_PREFIX) {
            return Err(io::Error::other(
                "refusing virtual output device: replay loop",
            ));
        }
        if !fixture_only && name.starts_with("mios-input-fixture-") {
            return Err(io::Error::other(
                "private test fixture is isolated from the live bridge",
            ));
        }
        if fixture_only && !name.starts_with("mios-input-fixture-") {
            return Err(io::Error::other("fixture gate refuses a physical device"));
        }
        let keys = codes(&bitset(fd, EV_KEY as u8)?);
        let ac = codes(&bitset(fd, EV_ABS as u8)?);
        let mut raw = RawInputId::default();
        ioctl_ptr(
            fd,
            read_ioctl(0x02, std::mem::size_of::<RawInputId>()),
            &mut raw,
        )?;
        let mut id = InputId {
            bustype: raw.bustype,
            vendor: raw.vendor,
            product: raw.product,
            version: raw.version,
            ..InputId::default()
        };
        if let Some(why) = refusal(&id, &keys, &ac) {
            return Err(io::Error::other(why));
        }
        // Only a node accepted as a controller gets its identity read (no sysfs walk for every keyboard scanned).
        id.phys = id_string(fd, 0x07);
        id.uniq = id_string(fd, 0x08);
        id.usb_serial = path
            .file_name()
            .map(|event| usb_serial_under(Path::new("/sys"), event))
            .unwrap_or_default();
        let mut axes = BTreeMap::new();
        let mut abs = BTreeMap::new();
        for code in ac {
            let mut info = AbsInfo::default();
            ioctl_ptr(
                fd,
                read_ioctl(0x40 + code as u8, std::mem::size_of::<AbsInfo>()),
                &mut info,
            )?;
            axes.insert(
                code,
                Axis {
                    min: info.minimum,
                    max: info.maximum,
                    value: info.value,
                },
            );
            abs.insert(code, info);
        }
        Ok(Self {
            file,
            path: path.into(),
            name,
            axes,
            keys,
            abs,
            id,
            grabbed: false,
            remap: BTreeMap::new(),
            unmap: BTreeMap::new(),
            quirks: vec![],
        })
    }
    /// USB vendor and product ids.
    pub fn usb_id(&self) -> (u16, u16) {
        (self.id.vendor, self.id.product)
    }
    /// This controller's stable identity under the SSOT's identity source order (see `controller_identity`).
    pub fn identity(&self, sources: &[crate::config::IdentitySource]) -> ControllerIdentity {
        controller_identity(
            self.id.vendor,
            self.id.product,
            &self.id.uniq,
            &self.id.usb_serial,
            &self.id.phys,
            &self.path,
            sources,
        )
    }
    /// Test devices built on ordinary files carry the identity a real node would report.
    #[cfg(test)]
    pub(crate) fn set_input_id(&mut self, id: InputId) {
        self.id = id;
    }
    /// The kernel driver bound to the device behind this event node (sysfs), e.g. xpad or playstation; None for
    /// uinput devices (no parent device).
    pub fn driver(&self) -> Option<String> {
        let event = self.path.file_name()?;
        let link = std::fs::read_link(
            Path::new("/sys/class/input")
                .join(event)
                .join("device/device/driver"),
        )
        .ok()?;
        link.file_name().map(|n| n.to_string_lossy().into_owned())
    }
    /// Apply the SSOT quirk table (O-7) to this device; returns the matching quirk names. Only codes the device
    /// reports are remapped (a source it never sends is inert, and must not invert a code it does send). A merged
    /// map that would route two of the device's buttons as one code is refused whole: the device keeps its codes.
    pub fn apply_quirks(
        &mut self,
        quirks: &BTreeMap<String, crate::config::Quirk>,
    ) -> Result<Vec<String>, String> {
        let (names, mut map) = crate::config::quirk_maps(
            quirks,
            self.driver().as_deref(),
            self.id.vendor,
            self.id.product,
        );
        map.retain(|from, _| self.keys.contains(from));
        self.remap.clear();
        self.unmap.clear();
        self.quirks.clear();
        if let Some((a, b, to)) = crate::config::quirk_collision(&self.keys, &map) {
            return Err(format!("quirks {names:?} refused for {}: codes 0x{a:x} and 0x{b:x} would both route as 0x{to:x}", self.path.display()));
        }
        self.unmap = map.iter().map(|(a, b)| (*b, *a)).collect();
        self.remap = map;
        self.quirks = names.clone();
        Ok(names)
    }
    /// A reported key code as the router sees it (positional).
    pub fn logical(&self, code: u16) -> u16 {
        self.remap.get(&code).copied().unwrap_or(code)
    }
    /// The router's events back in the driver's own codes, for the cloned virtual pad.
    pub fn physical_events(&self, events: &[Event]) -> Vec<Event> {
        events
            .iter()
            .map(|e| {
                if e.kind == EV_KEY {
                    Event::new(
                        e.kind,
                        self.unmap.get(&e.code).copied().unwrap_or(e.code),
                        e.value,
                    )
                } else {
                    *e
                }
            })
            .collect()
    }
    pub fn grabbed(&self) -> bool {
        self.grabbed
    }
    /// The pad reports its triggers only as axes (xpad: ABS_Z/ABS_RZ, no BTN_TL2/BTN_TR2): nav synthesizes edges.
    pub fn analog_triggers(&self) -> bool {
        !self.keys.contains(&0x138)
            && !self.keys.contains(&0x139)
            && (self.abs.contains_key(&2) || self.abs.contains_key(&5))
    }
    pub fn grab(&mut self) -> io::Result<()> {
        // A fixture pad's GrabProbe holds the grab for one ioctl pair while nobody else does: a few short retries
        // ride that out; a real owner still refuses after them.
        let mut tries = 0;
        loop {
            match ioctl_int(self.file.as_raw_fd(), ioc(1, b'E', 0x90, 4), 1) {
                Err(e) if e.raw_os_error() == Some(libc::EBUSY) && tries < 4 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                r => {
                    r?;
                    break;
                }
            }
        }
        self.grabbed = true;
        Ok(())
    }
    pub fn release(&mut self) {
        if self.grabbed {
            let _ = ioctl_int(self.file.as_raw_fd(), ioc(1, b'E', 0x90, 4), 0);
            self.grabbed = false;
        }
    }
    pub fn held_keys(&self) -> io::Result<BTreeSet<u16>> {
        let mut bits = [0u8; 128];
        ioctl_ptr(
            self.file.as_raw_fd(),
            read_ioctl(0x18, bits.len()),
            &mut bits,
        )?;
        Ok(codes(&bits).into_iter().map(|c| self.logical(c)).collect())
    }
    pub fn snapshot(&self) -> io::Result<(BTreeSet<u16>, BTreeMap<u16, Axis>)> {
        let fd = self.file.as_raw_fd();
        let keys = self.held_keys()?;
        let mut axes = BTreeMap::new();
        for code in self.axes.keys() {
            let mut info = AbsInfo::default();
            ioctl_ptr(
                fd,
                read_ioctl(0x40 + *code as u8, std::mem::size_of::<AbsInfo>()),
                &mut info,
            )?;
            axes.insert(
                *code,
                Axis {
                    min: info.minimum,
                    max: info.maximum,
                    value: info.value,
                },
            );
        }
        Ok((keys, axes))
    }
    pub fn read_events(&mut self) -> io::Result<Vec<Event>> {
        // A byte buffer avoids alignment and uninitialized-value assumptions.
        let size = std::mem::size_of::<InputEvent>();
        let mut bytes = vec![0u8; size * 64];
        let len = match self.file.read(&mut bytes) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(vec![]),
            r => r?,
        };
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "input device removed",
            ));
        }
        if len % size != 0 {
            return Err(io::Error::other("partial input_event"));
        }
        let mut out = vec![];
        for bytes in bytes[..len].chunks_exact(size) {
            // SAFETY: input_event is plain integers/timeval and read_unaligned
            // copies exactly one complete initialized kernel event.
            let e = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<InputEvent>()) };
            let code = if e.kind == EV_KEY {
                self.logical(e.code)
            } else {
                e.code
            };
            out.push(Event::new(e.kind, code, e.value));
        }
        Ok(out)
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        self.release();
    }
}
pub struct VirtualDevice {
    file: File,
    pub name: String,
}
/// The fixture tier's emit guard. A host app (Steam through SDL) reads every uinput pad, so an event a test pad
/// emits must reach exactly one exclusive reader, never an ungrabbed node. The probe keeps its own descriptor of the
/// pad's node and asks the kernel whether another descriptor holds EVIOCGRAB: taking the grab succeeds only while
/// nobody holds it (the probe then drops it at once and the caller must not emit).
pub struct GrabProbe {
    file: File,
    pub path: PathBuf,
}
impl GrabProbe {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(path)?;
        Ok(Self {
            file,
            path: path.to_owned(),
        })
    }
    /// Another descriptor holds the exclusive grab now.
    pub fn held_elsewhere(&self) -> bool {
        let fd = self.file.as_raw_fd();
        match ioctl_int(fd, ioc(1, b'E', 0x90, 4), 1) {
            Ok(()) => {
                let _ = ioctl_int(fd, ioc(1, b'E', 0x90, 4), 0);
                false
            }
            Err(e) => e.raw_os_error() == Some(libc::EBUSY),
        }
    }
    fn ungrabbed(&self) -> String {
        format!("refusing to emit on {}: no exclusive grab holds it (a host app such as Steam would read the event)", self.path.display())
    }
    /// Emit through `write` only while another descriptor holds the grab, then probe again. The kernel routes an event
    /// at write() time and userspace cannot make "grab held" and "write" one atomic step (holding the grab itself
    /// would starve the real reader), so a reader that lets go between the two probes is the one window left. The
    /// second probe makes that window fail closed: the caller learns of it (GrabLost) and stops emitting, so at most
    /// that one frame can have been ungrabbed and it is never silent.
    pub fn emit(&self, write: impl FnOnce() -> io::Result<()>) -> Result<(), EmitError> {
        if !self.held_elsewhere() {
            return Err(EmitError::Ungrabbed(self.ungrabbed()));
        }
        write().map_err(|e| EmitError::Io(e.to_string()))?;
        if self.held_elsewhere() {
            Ok(())
        } else {
            Err(EmitError::GrabLost(format!("{}: the exclusive grab was released while a frame was written; emitting stopped (that frame may have reached other readers)", self.path.display())))
        }
    }
}
#[derive(Debug, PartialEq)]
pub enum EmitError {
    /// Nobody held the grab: nothing was written.
    Ungrabbed(String),
    /// The write itself failed.
    Io(String),
    /// Written, but the grab was gone right after: fail closed.
    GrabLost(String),
}
impl std::fmt::Display for EmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EmitError::Ungrabbed(s) | EmitError::Io(s) | EmitError::GrabLost(s) => f.write_str(s),
        }
    }
}
/// What a uinput device may carry besides its ids and capabilities: a physical path (UI_SET_PHYS; empty = none).
#[derive(Default)]
struct UinputExtras<'a> {
    phys: &'a str,
}
impl VirtualDevice {
    fn create(
        name: &str,
        id: RawInputId,
        keys: &[u16],
        abs: &BTreeMap<u16, AbsInfo>,
        rel: &[u16],
    ) -> io::Result<Self> {
        Self::create_with(name, id, keys, abs, rel, &UinputExtras::default())
    }
    fn create_with(
        name: &str,
        id: RawInputId,
        keys: &[u16],
        abs: &BTreeMap<u16, AbsInfo>,
        rel: &[u16],
        extras: &UinputExtras<'_>,
    ) -> io::Result<Self> {
        if name.len() >= 80 || name.as_bytes().contains(&0) {
            return Err(io::Error::other("invalid virtual device name"));
        }
        let phys = std::ffi::CString::new(extras.phys)
            .map_err(|_| io::Error::other("invalid virtual device phys"))?;
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        for (kind, items) in [
            (EV_KEY, keys.to_vec()),
            (EV_ABS, abs.keys().copied().collect()),
            (EV_REL, rel.to_vec()),
        ] {
            if items.is_empty() {
                continue;
            }
            ioctl_int(fd, ioc(1, b'U', 100, 4), i32::from(kind))?;
            let nr = match kind {
                EV_KEY => 101,
                EV_REL => 102,
                EV_ABS => 103,
                _ => unreachable!(),
            };
            for code in items {
                ioctl_int(fd, ioc(1, b'U', nr, 4), i32::from(code))?;
            }
        }
        for (code, info) in abs {
            let mut a = UinputAbsSetup {
                code: *code,
                padding: 0,
                info: *info,
            };
            ioctl_ptr(
                fd,
                ioc(1, b'U', 4, std::mem::size_of::<UinputAbsSetup>()),
                &mut a,
            )?;
        }
        if !extras.phys.is_empty() {
            // UI_SET_PHYS = _IOW('U', 108, char *): the argument is the string's address.
            // SAFETY: phys is a live NUL-terminated buffer; uinput copies it before the call returns.
            let set = unsafe {
                libc::ioctl(
                    fd,
                    ioc(1, b'U', 108, std::mem::size_of::<*const libc::c_char>()) as _,
                    phys.as_ptr(),
                )
            };
            if set < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let mut setup = UinputSetup {
            id,
            name: [0; 80],
            ff_effects_max: 0,
        };
        setup.name[..name.len()].copy_from_slice(name.as_bytes());
        ioctl_ptr(
            fd,
            ioc(1, b'U', 3, std::mem::size_of::<UinputSetup>()),
            &mut setup,
        )?;
        ioctl_int(fd, ioc(0, b'U', 1, 0), 0)?;
        Ok(Self {
            file,
            name: name.into(),
        })
    }
    pub fn clone_gamepad(device: &Device) -> io::Result<Self> {
        Self::create(
            &format!(
                "{VIRTUAL_PREFIX}-{}",
                device
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
            ),
            device.id.raw(),
            &device.keys,
            &device.abs,
            &[],
        )
    }
    pub fn pointer() -> io::Result<Self> {
        Self::pointer_named(&format!("{VIRTUAL_PREFIX}-pointer"))
    }
    pub fn pointer_named(name: &str) -> io::Result<Self> {
        Self::create(
            name,
            RawInputId {
                bustype: 3,
                ..RawInputId::default()
            },
            &[0x110, 0x111],
            &BTreeMap::new(),
            // REL_X, REL_Y, REL_HWHEEL (C-11), REL_WHEEL.
            &[0, 1, 6, 8],
        )
    }
    /// C-07: the nav projection's virtual keyboard. udev classifies `mios-vctl-keyboard` as a keyboard (before the
    /// `mios-vctl-*` catch-all that hides the virtual pads from libinput); the compositor pins it to the US layout.
    pub fn keyboard() -> io::Result<Self> {
        Self::keyboard_named(&format!("{VIRTUAL_PREFIX}-keyboard"))
    }
    fn keyboard_named(name: &str) -> io::Result<Self> {
        Self::create(
            name,
            RawInputId {
                bustype: 6,
                vendor: 0,
                product: 0,
                version: 1,
            },
            &crate::nav::keyboard_codes(),
            &BTreeMap::new(),
            &[],
        )
    }
    /// I4: the agent virtual controller (`mios-inputd vpad`): a DualSense-like gamepad on BUS_VIRTUAL with positional
    /// face buttons, digital + analog triggers and a HAT d-pad. Its name is a seat's pad, an agent pad or a fixture.
    pub fn agent_pad(name: &str, vendor: u16, product: u16) -> io::Result<Self> {
        if name.starts_with(VIRTUAL_PREFIX) {
            return Err(io::Error::other(
                "an agent pad is an input, not a mios-vctl output",
            ));
        }
        let mut abs = BTreeMap::new();
        for code in [0u16, 1, 3, 4] {
            abs.insert(
                code,
                AbsInfo {
                    minimum: -32768,
                    maximum: 32767,
                    flat: 128,
                    ..AbsInfo::default()
                },
            );
        }
        for code in [2u16, 5] {
            abs.insert(
                code,
                AbsInfo {
                    minimum: 0,
                    maximum: 255,
                    ..AbsInfo::default()
                },
            );
        }
        for code in [16u16, 17] {
            abs.insert(
                code,
                AbsInfo {
                    minimum: -1,
                    maximum: 1,
                    ..AbsInfo::default()
                },
            );
        }
        Self::create(
            name,
            RawInputId {
                bustype: 6,
                vendor,
                product,
                version: 1,
            },
            &crate::vpad::KEYS,
            &abs,
            &[],
        )
    }
    pub fn fixture() -> io::Result<Self> {
        let mut abs = BTreeMap::new();
        for c in [0, 1, 3, 4] {
            abs.insert(
                c,
                AbsInfo {
                    minimum: -32768,
                    maximum: 32767,
                    ..AbsInfo::default()
                },
            );
        }
        let keys = (0x130..=0x13e).collect::<Vec<_>>();
        Self::create(
            "mios-input-fixture-controller",
            RawInputId {
                bustype: 3,
                vendor: 0x1209,
                product: 1,
                version: 1,
            },
            &keys,
            &abs,
            &[],
        )
    }
    fn fixture_keyboard() -> io::Result<Self> {
        let mut abs = BTreeMap::new();
        for code in [0, 1] {
            abs.insert(
                code,
                AbsInfo {
                    minimum: -32768,
                    maximum: 32767,
                    ..AbsInfo::default()
                },
            );
        }
        Self::create(
            "mios-input-fixture-keyboard",
            RawInputId {
                bustype: 3,
                ..RawInputId::default()
            },
            &[0x130, 0x1c, 0x1e, 0x2c],
            &abs,
            &[],
        )
    }
    fn fixture_keyboard_joystick() -> io::Result<Self> {
        let mut abs = BTreeMap::new();
        for code in [0, 1] {
            abs.insert(
                code,
                AbsInfo {
                    minimum: -32768,
                    maximum: 32767,
                    ..AbsInfo::default()
                },
            );
        }
        Self::create(
            "mios-input-fixture-keyboard-joystick",
            RawInputId {
                bustype: 3,
                vendor: 0x04d9,
                product: 0xa293,
                version: 1,
            },
            &[0x130],
            &abs,
            &[],
        )
    }
    pub fn write(&mut self, events: &[Event]) -> io::Result<()> {
        for e in events {
            let event = InputEvent {
                time: libc::timeval {
                    tv_sec: 0,
                    tv_usec: 0,
                },
                kind: e.kind,
                code: e.code,
                value: e.value,
            };
            // SAFETY: all InputEvent bytes (including timeval) are initialized;
            // repr(C) has no padding on supported Linux input ABIs.
            let b = unsafe {
                std::slice::from_raw_parts(
                    (&event as *const InputEvent).cast::<u8>(),
                    std::mem::size_of::<InputEvent>(),
                )
            };
            self.file.write_all(b)?;
        }
        Ok(())
    }
    pub fn event_path(&self) -> io::Result<PathBuf> {
        let mut sys = [0u8; 128];
        ioctl_ptr(self.file.as_raw_fd(), ioc(2, b'U', 44, sys.len()), &mut sys)?;
        let end = sys.iter().position(|c| *c == 0).unwrap_or(sys.len());
        let sys = String::from_utf8_lossy(&sys[..end]);
        for entry in std::fs::read_dir(Path::new("/sys/devices/virtual/input").join(sys.as_ref()))?
        {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("event") {
                let path = Path::new("/dev/input").join(entry.file_name());
                // devtmpfs publishes before udev sets the operator's input-group
                // access. The fixture must wait for usable permissions, not only
                // node existence (root-only tests otherwise hide this race).
                let _ready = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
                    .open(&path)?;
                return Ok(path);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "virtual device event node not ready",
        ))
    }
}
impl Drop for VirtualDevice {
    fn drop(&mut self) {
        let _ = ioctl_int(self.file.as_raw_fd(), ioc(0, b'U', 2, 0), 0);
    }
}
pub fn singleton(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    // SAFETY: flock acts only on this valid descriptor; closing releases it.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
        return Err(io::Error::other(
            "input bridge already owns this session/device",
        ));
    }
    Ok(file)
}
pub fn discover() -> io::Result<Vec<PathBuf>> {
    let mut paths = std::fs::read_dir("/dev/input")?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("event"))
        })
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}
pub fn monotonic_ns() -> i64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid clock ID and initialized writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec
        .saturating_mul(1_000_000_000)
        .saturating_add(t.tv_nsec)
}
/// Creates only owned virtual hardware; never discovers/grabs a physical pad.
pub fn private_fixture() -> Result<serde_json::Value, String> {
    let keyboard = VirtualDevice::fixture_keyboard().map_err(|e| e.to_string())?;
    let mut keyboard_rejected = false;
    for _ in 0..100 {
        if let Ok(p) = keyboard.event_path() {
            if p.exists() {
                keyboard_rejected = Device::open(&p, true)
                    .err()
                    .is_some_and(|e| e.to_string().contains("typing keyboard"));
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !keyboard_rejected {
        return Err("composite keyboard was misclassified as a controller".into());
    }
    drop(keyboard);
    let keyboard_joystick =
        VirtualDevice::fixture_keyboard_joystick().map_err(|e| e.to_string())?;
    let mut quirk_rejected = false;
    for _ in 0..100 {
        if let Ok(p) = keyboard_joystick.event_path() {
            if p.exists() {
                quirk_rejected = Device::open(&p, true)
                    .err()
                    .is_some_and(|e| e.to_string().contains("keyboard HID quirk"));
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !quirk_rejected {
        return Err("keyboard auxiliary joystick interface was misclassified".into());
    }
    drop(keyboard_joystick);
    let mut producer = VirtualDevice::fixture().map_err(|e| e.to_string())?;
    let mut path = None;
    for _ in 0..100 {
        if let Ok(p) = producer.event_path() {
            if p.exists() {
                path = Some(p);
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let path = path.ok_or("fixture did not enumerate")?;
    let probe = GrabProbe::open(&path).map_err(|e| e.to_string())?;
    if !Device::open(&path, false)
        .err()
        .is_some_and(|e| e.to_string().contains("isolated from the live bridge"))
    {
        return Err("private fixture could enter live controller routing".into());
    }
    let mut input = Device::open(&path, true).map_err(|e| e.to_string())?;
    let mut other = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| e.to_string())?;
    input.grab().map_err(|e| e.to_string())?;
    let sample = [
        Event::new(EV_KEY, 0x136, 1),
        Event::new(EV_SYN, SYN_REPORT, 0),
    ];
    probe
        .emit(|| producer.write(&sample))
        .map_err(|e| e.to_string())?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    let got = input.read_events().map_err(|e| e.to_string())?;
    if !got.iter().any(|e| *e == sample[0]) {
        return Err("fixture owner missed grabbed input".into());
    }
    let mut b = [0u8; 128];
    if !matches!(other.read(&mut b),Err(ref e)if e.kind()==io::ErrorKind::WouldBlock) {
        return Err("grabbed event leaked to second reader".into());
    }
    // The emit guard fails closed. The race is simulated without emitting anything: the "write" step only lets go of
    // the grab, so emit must report GrabLost; with nobody holding the grab, emit must refuse without calling write.
    let lost = probe.emit(|| {
        input.release();
        Ok(())
    });
    if !matches!(lost, Err(EmitError::GrabLost(_))) {
        return Err(format!(
            "a grab released during an emit was not reported: {lost:?}"
        ));
    }
    let mut called = false;
    let refused = probe.emit(|| {
        called = true;
        Ok(())
    });
    if called || !matches!(refused, Err(EmitError::Ungrabbed(_))) {
        return Err(format!("an ungrabbed emit reached write: {refused:?}"));
    }
    input.grab().map_err(|e| e.to_string())?;
    let mut output = VirtualDevice::clone_gamepad(&input).map_err(|e| e.to_string())?;
    let mut output_path = None;
    for _ in 0..100 {
        if let Ok(p) = output.event_path() {
            if p.exists() {
                output_path = Some(p);
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let replay_rejected = output_path.is_some_and(|p| {
        Device::open(&p, false)
            .err()
            .is_some_and(|e| e.to_string().contains("replay loop"))
    });
    if !replay_rejected {
        return Err("virtual controller re-entered discovery".into());
    }
    // A focused app owns the virtual pad while the host retains physical input.
    let output_path = output.event_path().map_err(|e| e.to_string())?;
    let mut app = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&output_path)
        .map_err(|e| e.to_string())?;
    ioctl_int(app.as_raw_fd(), ioc(1, b'E', 0x90, 4), 1).map_err(|e| e.to_string())?;
    let ordinary = [
        Event::new(EV_KEY, 0x131, 1),
        Event::new(EV_SYN, SYN_REPORT, 0),
    ];
    probe
        .emit(|| producer.write(&ordinary))
        .map_err(|e| e.to_string())?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    let incoming = input.read_events().map_err(|e| e.to_string())?;
    if !incoming.contains(&ordinary[0]) {
        return Err("app grabbing virtual output starved physical input".into());
    }
    output.write(&incoming).map_err(|e| e.to_string())?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    if app.read(&mut b).is_err() {
        return Err("ordinary replay did not reach captured virtual app".into());
    }
    // A second bridge cannot own the same source, and its failed attempt must
    // not release the first owner's descriptor.
    let mut duplicate = Device::open(&path, true).map_err(|e| e.to_string())?;
    if duplicate.grab().is_ok() {
        return Err("duplicate physical owner accepted".into());
    }
    drop(duplicate);
    input.release();
    // The release restores the other reader: it can now take the grab itself (proof without an ungrabbed event), and
    // a grabbed event then reaches it.
    let grab = ioc(1, b'E', 0x90, 4);
    if ioctl_int(other.as_raw_fd(), grab, 1).is_err() {
        return Err("release did not restore other reader".into());
    }
    probe
        .emit(|| {
            producer.write(&[
                Event::new(EV_KEY, 0x136, 0),
                Event::new(EV_SYN, SYN_REPORT, 0),
            ])
        })
        .map_err(|e| e.to_string())?;
    std::thread::sleep(std::time::Duration::from_millis(20));
    let restored = other.read(&mut b).is_ok();
    let _ = ioctl_int(other.as_raw_fd(), grab, 0);
    if !restored {
        return Err("release did not restore other reader".into());
    }
    let mut signal_results = vec![];
    for signal in [libc::SIGTERM, libc::SIGKILL] {
        let mut child =
            std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
                .arg("fixture-grab")
                .arg(&path)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
        let mut stdout = child.stdout.take().ok_or("fixture child stdout missing")?;
        // SAFETY: fcntl changes only our valid pipe descriptor to nonblocking.
        unsafe {
            libc::fcntl(stdout.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut ready = String::new();
        while std::time::Instant::now() < deadline {
            let mut chunk = [0u8; 64];
            match stdout.read(&mut chunk) {
                Ok(n) => ready.push_str(&String::from_utf8_lossy(&chunk[..n])),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.to_string());
                }
            }
            if ready.contains("ready") {
                break;
            }
            if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if !ready.contains("ready") {
            let _ = child.kill();
            let _ = child.wait();
            return Err("fixture child failed to acquire its private device".into());
        }
        // SAFETY: this PID is our still-running owned fixture child.
        unsafe {
            libc::kill(child.id() as i32, signal);
        }
        child.wait().map_err(|e| e.to_string())?;
        // The killed child's grab is gone when the other reader can take it; a grabbed event then reaches it.
        if ioctl_int(other.as_raw_fd(), grab, 1).is_err() {
            return Err(format!("signal {signal} left private device grabbed"));
        }
        // Drain previous events before proving a new press reaches the reader.
        while other.read(&mut b).is_ok() {}
        let mut batch = vec![
            Event::new(EV_KEY, 0x131, if signal == libc::SIGTERM { 0 } else { 1 }),
            Event::new(EV_SYN, SYN_REPORT, 0),
        ];
        if signal != libc::SIGTERM {
            // Leave nothing held: the device's last state is all released.
            batch.extend([
                Event::new(EV_KEY, 0x131, 0),
                Event::new(EV_SYN, SYN_REPORT, 0),
            ]);
        }
        probe
            .emit(|| producer.write(&batch))
            .map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(20));
        let reached = other.read(&mut b).is_ok();
        let _ = ioctl_int(other.as_raw_fd(), grab, 0);
        if !reached {
            return Err(format!("signal {signal} left private device grabbed"));
        }
        signal_results.push(signal);
    }
    Ok(
        serde_json::json!({"fixture":"private-uinput","isolated_from_live_bridge":true,"grab_owner_received":true,"other_reader_blocked":true,"release_restored_reader":true,"replay_loop_rejected":true,"grab_lost_fails_closed":true,"duplicate_owner_rejected":true,"typing_keyboard_rejected":true,"keyboard_aux_joystick_rejected":true,"virtual_app_grab_preserves_host_input":true,"ordinary_input_replayed":true,"release_after_signals":signal_results}),
    )
}

/// C-07 proof without touching any session: create the bridge's virtual keyboard under a fixture name (still inside the
/// `mios-vctl-*` libinput-ignored namespace), grab its event node exclusively before writing, project each `key:` chord
/// as the bridge does, and report what an exclusive reader received.
pub fn fixture_keys(chords: &[String]) -> Result<serde_json::Value, String> {
    let parsed = chords
        .iter()
        .map(|c| crate::nav::parse_key_chord(c.strip_prefix("key:").unwrap_or(c)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut kbd = VirtualDevice::keyboard_named(&format!("{VIRTUAL_PREFIX}-fixture-keyboard"))
        .map_err(|e| e.to_string())?;
    let mut path = None;
    for _ in 0..200 {
        if let Ok(p) = kbd.event_path() {
            path = Some(p);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let path = path.ok_or("fixture keyboard did not enumerate")?;
    let mut reader = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|e| e.to_string())?;
    ioctl_int(reader.as_raw_fd(), ioc(1, b'E', 0x90, 4), 1)
        .map_err(|e| format!("exclusive grab of the fixture keyboard: {e}"))?;
    let rejected = Device::open(&path, false)
        .err()
        .is_some_and(|e| e.to_string().contains("replay loop"));
    let mut strokes = vec![];
    for chord in &parsed {
        kbd.write(&crate::nav::stroke(chord))
            .map_err(|e| e.to_string())?;
        std::thread::sleep(std::time::Duration::from_millis(20));
        let size = std::mem::size_of::<InputEvent>();
        let mut bytes = vec![0u8; size * 64];
        let n = match reader.read(&mut bytes) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => 0,
            Err(e) => return Err(e.to_string()),
        };
        let keys: Vec<(u16, i32)> = bytes[..n]
            .chunks_exact(size)
            .map(|b| {
                // SAFETY: one complete kernel input_event per chunk.
                let e = unsafe { std::ptr::read_unaligned(b.as_ptr().cast::<InputEvent>()) };
                (e.kind, e.code, e.value)
            })
            .filter(|(k, _, _)| *k == EV_KEY)
            .map(|(_, c, v)| (c, v))
            .collect();
        strokes.push(keys);
    }
    Ok(
        serde_json::json!({"keyboard": kbd.name, "path": path, "exclusive_reader": true, "rejected_by_discovery": rejected, "strokes": strokes}),
    )
}

/// Only the parent fixture invokes this helper on its explicitly named virtual pad.
pub fn fixture_grab(path: &Path) -> Result<(), String> {
    let mut device = Device::open(path, true).map_err(|e| e.to_string())?;
    device.grab().map_err(|e| e.to_string())?;
    println!("ready");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// A private test pad: a uinput device named `mios-input-fixture-<layout>` that only the fixture tier may open.
/// stdin carries JSON lines: {"events":[[kind,code,value],...]} writes one batch, {"sleep_ms":N} waits, and EOF
/// destroys the device. A batch is written only while another descriptor (the bridge's or the test's) holds the pad's
/// exclusive grab; an ungrabbed batch is refused and the fixture exits, so no host app ever reads a test event. Layouts emulate a driver's code layout (O-7): its USB ids, axis ranges and which codes exist.
/// The test writes the codes that driver reports (xpad: physical Y = 0x134, X = 0x133; DualSense: positional).
///   dualsense          054c:0ce6, BTN_TL2/TR2 digital + ABS_Z/RZ, HAT d-pad
///   xpad               045e:028e, triggers only as ABS_Z/RZ, HAT d-pad
///   xpad-dpad-buttons  045e:028e, xpad's dpad_to_buttons mode: BTN_TRIGGER_HAPPY1..4 (left, right, up, down), no HAT
pub fn fixture_pad(layout: &str) -> Result<(), String> {
    // xpad reports its triggers only as ABS_Z/ABS_RZ (no BTN_TL2/BTN_TR2); DualSense reports both.
    let (vendor, product, trigger_max, digital_triggers, hat) = match layout {
        "dualsense" => (0x054c, 0x0ce6, 255, true, true),
        "xpad" => (0x045e, 0x028e, 255, false, true),
        "xpad-dpad-buttons" => (0x045e, 0x028e, 255, false, false),
        _ => {
            return Err(format!(
                "unknown fixture layout {layout} (dualsense, xpad, xpad-dpad-buttons)"
            ))
        }
    };
    let mut abs = BTreeMap::new();
    for code in [0u16, 1, 3, 4] {
        abs.insert(
            code,
            AbsInfo {
                minimum: -32768,
                maximum: 32767,
                ..AbsInfo::default()
            },
        );
    }
    for code in [2u16, 5] {
        abs.insert(
            code,
            AbsInfo {
                minimum: 0,
                maximum: trigger_max,
                ..AbsInfo::default()
            },
        );
    }
    if hat {
        for code in [16u16, 17] {
            abs.insert(
                code,
                AbsInfo {
                    minimum: -1,
                    maximum: 1,
                    ..AbsInfo::default()
                },
            );
        }
    }
    let mut keys = (0x130..=0x13e)
        .filter(|c| {
            ![0x132, 0x135].contains(c) && (digital_triggers || ![0x138, 0x139].contains(c))
        })
        .collect::<Vec<_>>();
    if !hat {
        keys.extend(0x2c0..=0x2c3);
    }
    let mut pad = VirtualDevice::create(
        &format!("mios-input-fixture-{layout}"),
        RawInputId {
            bustype: 3,
            vendor,
            product,
            version: 1,
        },
        &keys,
        &abs,
        &[],
    )
    .map_err(|e| e.to_string())?;
    let mut path = None;
    for _ in 0..200 {
        if let Ok(p) = pad.event_path() {
            path = Some(p);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let path = path.ok_or("fixture pad did not enumerate")?;
    let probe = GrabProbe::open(&path).map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::json!({"fixture_pad": layout, "path": path, "name": pad.name, "emits": "grabbed-only"})
    );
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    let stdin = io::stdin();
    loop {
        line.clear();
        if stdin.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Ok(());
        }
        let v: serde_json::Value = serde_json::from_str(line.trim()).map_err(|e| e.to_string())?;
        if let Some(ms) = v.get("sleep_ms").and_then(serde_json::Value::as_u64) {
            std::thread::sleep(std::time::Duration::from_millis(ms.min(10_000)));
        }
        if let Some(events) = v.get("events").and_then(serde_json::Value::as_array) {
            let mut batch = vec![];
            for e in events {
                let t = e
                    .as_array()
                    .filter(|t| t.len() == 3)
                    .ok_or("event must be [kind, code, value]")?;
                let n = |i: usize| t[i].as_i64().ok_or("event fields must be integers");
                batch.push(Event::new(
                    u16::try_from(n(0)?).map_err(|e| e.to_string())?,
                    u16::try_from(n(1)?).map_err(|e| e.to_string())?,
                    i32::try_from(n(2)?).map_err(|e| e.to_string())?,
                ));
            }
            batch.push(Event::new(EV_SYN, SYN_REPORT, 0));
            // Nothing is ever emitted while no exclusive reader (the bridge's or the test's grab) holds the pad.
            probe
                .emit(|| pad.write(&batch))
                .map_err(|e| e.to_string())?;
        }
        println!("{}", serde_json::json!({"ok": true}));
        std::io::stdout().flush().map_err(|e| e.to_string())?;
    }
}

#[cfg(test)]
include!("mios-controller-acceptance-linux.rs");

#[cfg(test)]
mod device_class_tests {
    //! Which evdev nodes the bridge may own, from the ids and capabilities real drivers report.
    use super::*;

    /// A sysfs capability mask (`capabilities/key` and friends): hex words, most significant first.
    fn sysfs_bits(mask: &str) -> Vec<u16> {
        let words: Vec<u64> = mask
            .split_whitespace()
            .rev()
            .map(|w| u64::from_str_radix(w, 16).unwrap())
            .collect();
        (0..words.len() * 64)
            .filter(|n| words[n / 64] & (1 << (n % 64)) != 0)
            .map(|n| n as u16)
            .collect()
    }
    fn id(bustype: u16, vendor: u16, product: u16) -> InputId {
        InputId {
            bustype,
            vendor,
            product,
            version: 1,
            ..InputId::default()
        }
    }
    const PAD_ABS: [u16; 8] = [0, 1, 2, 3, 4, 5, 16, 17];

    #[test]
    fn the_b550_xbox_series_pad_on_xone_is_a_controller_and_gets_the_xbox_face_swap() {
        // Captured on b550 (045e:0b12 wired, handed from xpad to xone-gip-gamepad, Bus=0006 under gip0.0).
        let keys = sysfs_bits("7cdb000000000000 0 8000000000 0 0");
        let abs = sysfs_bits("3003f");
        assert_eq!(abs, PAD_ABS);
        assert_eq!(
            keys,
            [0xa7, 0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e],
            "KEY_RECORD (Share), A B X Y, LB RB, View Menu Guide, L3 R3: no BTN_C/Z, no digital triggers"
        );
        assert_eq!(refusal(&id(6, 0x045e, 0x0b12), &keys, &abs), None);
        // xone reports the Xbox labels as xpad does: X (left) = BTN_X = 0x133 = BTN_NORTH, Y (top) = BTN_Y =
        // 0x134 = BTN_WEST. The shipped xpad quirk (matched for xone by the USB id) swaps exactly those two; its
        // dpad_to_buttons sources are codes this pad never reports (its d-pad is the HAT), so they stay inert.
        let v: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let (g, _) = crate::config::GlobalConfig::from_value(&v).unwrap();
        let (names, mut map) = crate::config::quirk_maps(
            &g.controller.quirks,
            Some("xone-gip-gamepad"),
            0x045e,
            0x0b12,
        );
        assert_eq!(names, ["xpad"]);
        map.retain(|from, _| keys.contains(from));
        assert_eq!(map, BTreeMap::from([(0x133, 0x134), (0x134, 0x133)]));
        assert_eq!(crate::config::quirk_collision(&keys, &map), None);
        let device = Device {
            file: tempfile::tempfile().unwrap(),
            path: PathBuf::from("owned-inert-xone-fixture"),
            name: "Microsoft Xbox Controller".into(),
            axes: BTreeMap::new(),
            keys: keys.clone(),
            abs: abs.iter().map(|c| (*c, AbsInfo::default())).collect(),
            id: id(6, 0x045e, 0x0b12),
            grabbed: false,
            remap: BTreeMap::new(),
            unmap: BTreeMap::new(),
            quirks: vec![],
        };
        assert!(
            device.analog_triggers(),
            "triggers only as ABS_Z/RZ: nav synthesizes their edges"
        );
    }

    #[test]
    fn keyboards_touchpads_sensors_and_the_obins_joystick_are_not_controllers() {
        let keyboard: Vec<u16> = (1..=0x58).collect();
        assert!(refusal(&id(3, 0x046d, 0xc31c), &keyboard, &[])
            .is_some_and(|w| w.contains("typing keyboard")));
        // DualSense's touchpad and motion-sensor nodes (hid-playstation): no BTN_SOUTH.
        let touchpad = [0x110, 0x145, 0x14a, 0x14d];
        assert!(refusal(
            &id(3, 0x054c, 0x0ce6),
            &touchpad,
            &[0, 1, 0x2f, 0x35, 0x36, 0x39]
        )
        .is_some_and(|w| w.contains("not a gamepad")));
        assert!(refusal(&id(3, 0x054c, 0x0ce6), &[], &[0, 1, 2, 3, 4, 5])
            .is_some_and(|w| w.contains("not a gamepad")));
        assert!(refusal(&id(3, 0x04d9, 0xa293), &[0x130], &[0, 1])
            .is_some_and(|w| w.contains("keyboard HID quirk")));
    }

    #[test]
    fn dualsense_xpad_and_the_agent_pad_are_controllers() {
        let dualsense = [
            0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x138, 0x139, 0x13a, 0x13b, 0x13c, 0x13d,
            0x13e,
        ];
        assert_eq!(refusal(&id(3, 0x054c, 0x0ce6), &dualsense, &PAD_ABS), None);
        let xpad360 = [
            0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e,
        ];
        assert_eq!(refusal(&id(3, 0x045e, 0x028e), &xpad360, &PAD_ABS), None);
        assert_eq!(
            refusal(&id(6, 0x1209, 0x4d50), &crate::vpad::KEYS, &PAD_ABS),
            None
        );
    }

    #[test]
    fn a_steam_input_virtual_gamepad_is_not_a_second_controller() {
        // Steam Input re-emits a pad it reads (a DualSense through hidraw, or this bridge's own mios-vctl clone of a
        // grabbed pad) as "Microsoft X-Box 360 pad N", 28de:11ff, an ordinary gamepad node. Owned as a controller,
        // every press would run through two routers (Guide and the capture chord fire twice), the grab would starve
        // the game Steam made it for, and its own mios-vctl clone would be one more pad for Steam to mirror.
        let steam = [
            0x130, 0x131, 0x133, 0x134, 0x136, 0x137, 0x13a, 0x13b, 0x13c, 0x13d, 0x13e,
        ];
        assert!(refusal(&id(3, 0x28de, 0x11ff), &steam, &PAD_ABS)
            .is_some_and(|w| w.contains("Steam Input virtual gamepad")));
        // Valve's physical pads stay controllers: the Steam Deck's own hid-steam node is 28de:1205.
        assert_eq!(refusal(&id(3, 0x28de, 0x1205), &steam, &PAD_ABS), None);
    }

    #[test]
    fn a_tablet_pad_with_many_express_keys_is_not_a_controller() {
        // The wacom driver numbers pad buttons BTN_0..BTN_9, then BTN_A.. (BTN_A is BTN_SOUTH) and BTN_BASE..; it
        // also gives every pad node a dummy ABS_X/ABS_Y (0..1) and BTN_STYLUS for xf86-input-wacom and libwacom. So a
        // pad with more than ten buttons (Cintiq 24HD, 22HD, 27QHD, the ExpressKey Remote) has the gamepad shape;
        // grabbing it takes the tablet's ExpressKeys from the desktop.
        let mut express_keys: Vec<u16> = (0x100..=0x109).collect();
        express_keys.extend(0x130..=0x135);
        express_keys.extend([0x126, 0x127, 0x14b]);
        assert!(
            refusal(&id(3, 0x056a, 0x00f4), &express_keys, &[0, 1, 0x08, 0x28])
                .is_some_and(|w| w.contains("tablet")),
            "Wacom pad node accepted as a controller"
        );
        // A pen or touch node never has BTN_SOUTH, but a digitizer bit alone is enough to refuse a node.
        assert!(
            refusal(&id(3, 0x056a, 0x00f4), &[0x130, 0x140, 0x14a], &[0, 1])
                .is_some_and(|w| w.contains("tablet"))
        );
    }
}

/// Live tests create private uinput devices; without a writable /dev/uinput (a container) they skip and say why.
#[cfg(test)]
fn uinput_unwritable() -> Option<String> {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/uinput")
        .err()
        .map(|e| e.to_string())
}
/// The event node of a private uinput device once it is usable (as private_fixture waits for it).
#[cfg(test)]
fn enumerated(pad: &VirtualDevice) -> PathBuf {
    for _ in 0..200 {
        if let Ok(path) = pad.event_path() {
            return path;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{} did not enumerate", pad.name);
}

#[cfg(test)]
mod identity_tests {
    //! The stable controller id and the sysfs walk to a pad's USB serial, from what the b550 Xbox Series pad
    //! (045e:0b12, wired) reports under xpad (USB, phys usb-...-4/input0, no uniq) and, after the boot handover, under
    //! xone (BUS_VIRTUAL, phys gip0.0/input0, uniq 09710287514149). The serial is a stand-in for the pad's own.
    use super::*;
    use crate::config::IdentitySource::{self, Phys, Uniq, UsbSerial};
    const ORDER: [IdentitySource; 3] = [UsbSerial, Uniq, Phys];
    const SERIAL: &str = "3039000000000001";
    fn xpad_view(sources: &[IdentitySource]) -> ControllerIdentity {
        controller_identity(
            0x045e,
            0x0b12,
            "",
            SERIAL,
            "usb-0000:0b:00.3-4/input0",
            Path::new("/dev/input/event16"),
            sources,
        )
    }
    fn xone_view(sources: &[IdentitySource]) -> ControllerIdentity {
        controller_identity(
            0x045e,
            0x0b12,
            "09710287514149",
            SERIAL,
            "gip0.0/input0",
            Path::new("/dev/input/event17"),
            sources,
        )
    }

    #[test]
    fn two_pads_of_one_model_with_different_uniq_get_different_ids() {
        // Two Bluetooth pads of one model on one adapter: same VID:PID, same phys (the adapter's address), no USB
        // serial; only uniq (each pad's own address) tells them apart.
        let pad = |uniq: &str| {
            controller_identity(
                0x045e,
                0x0b13,
                uniq,
                "",
                "c8:5e:a9:00:00:01",
                Path::new("/dev/input/event20"),
                &ORDER,
            )
        };
        let (a, b) = (pad("98:7a:14:00:00:01"), pad("98:7a:14:00:00:02"));
        assert_ne!(a.id, b.id);
        for id in [&a, &b] {
            assert_eq!((id.strength, id.source), (IdentityStrength::Strong, "uniq"));
        }
    }

    #[test]
    fn the_same_pad_keeps_its_id_across_replug() {
        assert_eq!(xpad_view(&ORDER), xpad_view(&ORDER));
        // Replugged into another port: a new event node and phys, the same serial.
        let replugged = controller_identity(
            0x045e,
            0x0b12,
            "",
            SERIAL,
            "usb-0000:0b:00.3-2/input0",
            Path::new("/dev/input/event23"),
            &ORDER,
        );
        assert_eq!(replugged, xpad_view(&ORDER));
        assert!(
            replugged.id.starts_with("ctl-")
                && replugged.id.len() == 20
                && replugged.id[4..]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{}",
            replugged.id
        );
    }

    #[test]
    fn a_pad_without_uniq_or_usb_serial_is_named_weakly() {
        let phys = "usb-0000:0b:00.3-4/input0";
        let named = |phys: &str, event: &str, sources: &[IdentitySource]| {
            controller_identity(0x054c, 0x0ce6, "", "", phys, Path::new(event), sources)
        };
        let by_phys = named(phys, "/dev/input/event16", &ORDER);
        assert_eq!(
            (by_phys.strength, by_phys.source),
            (IdentityStrength::Weak, "phys")
        );
        // Even when phys is not listed, it is the weak fallback before the event node.
        assert_eq!(
            named(phys, "/dev/input/event16", &[UsbSerial, Uniq]),
            by_phys
        );
        let by_port = named("", "/dev/input/event16", &ORDER);
        assert_eq!(
            (by_port.strength, by_port.source),
            (IdentityStrength::Weak, "port")
        );
        assert_ne!(by_port.id, by_phys.id);
        assert_ne!(named("", "/dev/input/event17", &ORDER).id, by_port.id);
    }

    #[test]
    fn xpad_and_xone_name_one_pad_alike_by_its_usb_serial() {
        let (xpad, xone) = (xpad_view(&ORDER), xone_view(&ORDER));
        assert_eq!(xpad, xone, "the bus type and phys differ; the id must not");
        assert_eq!(
            (xone.strength, xone.source),
            (IdentityStrength::Strong, "usb_serial")
        );
    }

    #[test]
    fn the_identity_source_order_is_honoured() {
        let uniq_first = xone_view(&[Uniq, UsbSerial, Phys]);
        assert_eq!(uniq_first.source, "uniq");
        assert_ne!(uniq_first.id, xone_view(&ORDER).id);
        let phys_first = xone_view(&[Phys, Uniq, UsbSerial]);
        assert_eq!(
            (phys_first.strength, phys_first.source),
            (IdentityStrength::Weak, "phys")
        );
        assert_ne!(phys_first.id, uniq_first.id);
        // xpad has no uniq, so a uniq-first order falls through to its serial.
        assert_eq!(xpad_view(&[Uniq, UsbSerial, Phys]), xpad_view(&ORDER));
    }

    #[test]
    fn blank_identity_values_are_skipped_and_values_are_trimmed() {
        let blank_uniq = controller_identity(
            0x045e,
            0x0b12,
            " \t",
            " ",
            "gip0.0/input0",
            Path::new("/dev/input/event17"),
            &ORDER,
        );
        assert_eq!(blank_uniq.source, "phys");
        let padded = controller_identity(
            0x045e,
            0x0b12,
            "",
            &format!(" {SERIAL}\n"),
            "",
            Path::new("/dev/input/event16"),
            &ORDER,
        );
        assert_eq!(padded, xpad_view(&ORDER));
    }

    #[test]
    fn the_id_is_fnv1a_over_the_documented_bytes() {
        // Computed outside Rust: FNV-1a 64 of b"045e:0b12\0usb_serial\x003039000000000001". A change here renames every
        // controller a peer or a lease remembers.
        assert_eq!(xpad_view(&ORDER).id, "ctl-c756acf80f8cd4d3");
        assert_eq!(
            fnv1a64(b"a"),
            0xaf63_dc4c_8601_ec8c,
            "the published FNV-1a 64 vector"
        );
    }

    /// Live: the kernel's own answers for a node opened as a controller. A private uinput pad with a physical path
    /// (uinput cannot give a device a uniq, so EVIOCGUNIQ answers ENOENT) is named weakly by that path, exactly as the
    /// pure derivation names it. Skips without a writable /dev/uinput.
    #[test]
    fn an_opened_controller_reads_its_phys_and_an_absent_uniq_from_the_kernel() {
        if let Some(why) = uinput_unwritable() {
            eprintln!("skipped: needs a writable /dev/uinput ({why})");
            return;
        }
        let abs: BTreeMap<u16, AbsInfo> = [0u16, 1]
            .into_iter()
            .map(|code| {
                (
                    code,
                    AbsInfo {
                        minimum: -32768,
                        maximum: 32767,
                        ..AbsInfo::default()
                    },
                )
            })
            .collect();
        let keys: Vec<u16> = (0x130..=0x13e).collect();
        let pad = VirtualDevice::create_with(
            "mios-input-fixture-identity",
            RawInputId {
                bustype: 3,
                vendor: 0x1209,
                product: 1,
                version: 1,
            },
            &keys,
            &abs,
            &[],
            &UinputExtras {
                phys: "mios-fixture/input0",
            },
        )
        .unwrap();
        let device = Device::open(&enumerated(&pad), true).unwrap();
        assert_eq!(device.id.phys, "mios-fixture/input0");
        assert_eq!(device.id.uniq, "");
        assert_eq!(
            device.id.usb_serial, "",
            "a uinput node has no USB ancestor"
        );
        let identity = device.identity(&ORDER);
        assert_eq!(
            (identity.strength, identity.source),
            (IdentityStrength::Weak, "phys")
        );
        assert_eq!(
            identity,
            controller_identity(
                0x1209,
                1,
                "",
                "",
                "mios-fixture/input0",
                Path::new("/x"),
                &ORDER
            )
        );
    }

    /// A private sysfs tree laid out as the kernel lays out the b550 pad: the root hub usb3 (its serial is its PCI
    /// address), the pad 3-4 with its serial, the interface 3-4:1.0, xpad's input device under the interface and
    /// xone's under the gip adapter it creates there; plus a serial-less pad and a Bluetooth pad.
    #[test]
    fn the_usb_serial_comes_from_the_first_usb_device_above_the_node() {
        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        let dir = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let hub = "devices/pci0000:00/0000:00:08.1/0000:0b:00.3/usb3";
        std::fs::write(dir(hub).join("idVendor"), "1d6b\n").unwrap();
        std::fs::write(dir(hub).join("serial"), "0000:0b:00.3\n").unwrap();
        let pad = format!("{hub}/3-4");
        std::fs::write(dir(&pad).join("idVendor"), "045e\n").unwrap();
        std::fs::write(dir(&pad).join("serial"), format!("{SERIAL}\n")).unwrap();
        let bare = format!("{hub}/3-2");
        std::fs::write(dir(&bare).join("idVendor"), "1209\n").unwrap();
        let node = |event: &str, input_dir: &str| {
            let input = dir(input_dir);
            let event_dir = dir(&format!("{input_dir}/{event}"));
            std::os::unix::fs::symlink(
                format!("../../{}", input.file_name().unwrap().to_string_lossy()),
                event_dir.join("device"),
            )
            .unwrap();
            dir("class/input");
            std::os::unix::fs::symlink(
                format!("../../{input_dir}/{event}"),
                root.join("class/input").join(event),
            )
            .unwrap();
        };
        node("event16", &format!("{pad}/3-4:1.0/input/input40"));
        node(
            "event17",
            &format!("{pad}/3-4:1.0/gip0/gip0.0/input/input41"),
        );
        node("event18", &format!("{bare}/3-2:1.0/input/input42"));
        node(
            "event19",
            "devices/pci0000:00/0000:00:14.0/bluetooth/hci0/hci0:256/0005:045E:0B13.0007/input/input43",
        );
        let serial = |event: &str| usb_serial_under(root, std::ffi::OsStr::new(event));
        assert_eq!(serial("event16"), SERIAL, "xpad");
        assert_eq!(serial("event17"), SERIAL, "xone");
        assert_eq!(
            serial("event18"),
            "",
            "a pad without a serial never takes its root hub's"
        );
        assert_eq!(serial("event19"), "", "Bluetooth has no USB device");
        assert_eq!(serial("event99"), "", "a node sysfs does not list");
    }
}

#[cfg(test)]
mod xbox_gip_rule_tests {
    //! 71-mios-xbox-gip.rules against a private sysfs tree. The rule's match keys are evaluated for each event as udev
    //! does, and its RUN program runs under the real shell with /sys, /run and modprobe re-rooted in a temporary
    //! directory. The kernel side is emulated: writing the interface name to <driver>/unbind or <driver>/bind moves
    //! it (a directory in place of xone-wired/bind makes that bind fail, as xone-wired fails for an interface it
    //! refuses), and every bind that lands on xpad delivers the next "bind" event, which udev runs the rule for.
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const RULE: &str = include_str!("../../../../usr/lib/udev/rules.d/71-mios-xbox-gip.rules");
    const KERNEL: &str = "3-4:1.0";
    const DEVPATH: &str = "/devices/pci0000:00/0000:00:08.1/0000:0b:00.3/usb3/3-4/3-4:1.0";

    struct Rule {
        /// (key, equal, alternatives): `KEY=="a|b"` or `KEY!="a|b"`.
        matches: Vec<(String, bool, Vec<String>)>,
        run: String,
    }

    /// The rule file's rules: comma-separated `KEY op "value"` pairs (quotes protect commas).
    fn rules() -> Vec<Rule> {
        let mut out = vec![];
        for line in RULE.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (mut parts, mut cur, mut quoted) = (vec![], String::new(), false);
            for c in line.chars() {
                match c {
                    '"' => {
                        quoted = !quoted;
                        cur.push(c);
                    }
                    ',' if !quoted => parts.push(std::mem::take(&mut cur)),
                    _ => cur.push(c),
                }
            }
            parts.push(cur);
            let mut rule = Rule {
                matches: vec![],
                run: String::new(),
            };
            for part in parts.iter().map(|p| p.trim()) {
                let (key, op, value) = ["==", "!=", "+="]
                    .iter()
                    .find_map(|op| part.split_once(op).map(|(k, v)| (k, *op, v)))
                    .unwrap_or_else(|| panic!("unsupported rule token {part:?}"));
                let value = value
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or_else(|| panic!("unquoted value in {part:?}"));
                match (key, op) {
                    ("RUN", "+=") => rule.run = value.to_owned(),
                    (_, "==") | (_, "!=") => rule.matches.push((
                        key.to_owned(),
                        op == "==",
                        value.split('|').map(str::to_owned).collect(),
                    )),
                    _ => panic!("unsupported assignment {part:?}"),
                }
            }
            out.push(rule);
        }
        assert!(!out.is_empty(), "the rule file holds a rule");
        out
    }

    /// udev's substitutions in a RUN string: %k, %p, $kernel, $devpath, and the escapes %% and $$. Anything else
    /// would be substituted (or refused) by udev, so it fails here instead of reaching the shell.
    fn substitute(s: &str) -> String {
        let mut out = String::new();
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '%' => match it.next() {
                    Some('k') => out.push_str(KERNEL),
                    Some('p') => out.push_str(DEVPATH),
                    Some('%') => out.push('%'),
                    other => panic!("udev would substitute %{other:?} in the RUN string"),
                },
                '$' => {
                    if it.peek() == Some(&'$') {
                        it.next();
                        out.push('$');
                        continue;
                    }
                    let word: String =
                        std::iter::from_fn(|| it.next_if(|c| c.is_ascii_alphabetic())).collect();
                    match word.as_str() {
                        "kernel" => out.push_str(KERNEL),
                        "devpath" => out.push_str(DEVPATH),
                        _ => panic!("udev would substitute ${word} in the RUN string (write $$ for the shell)"),
                    }
                }
                _ => out.push(c),
            }
        }
        out
    }

    /// The shell program of `/usr/bin/sh -c '<program>'`, with /sys/, /run/ and modprobe moved under `root`.
    fn program(run: &str, root: &Path) -> String {
        let script = run
            .strip_prefix("/usr/bin/sh -c '")
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or_else(|| panic!("RUN is not a single-quoted sh -c program: {run}"));
        assert!(!script.contains('\''), "one quoted argument");
        let script = substitute(script);
        let modprobe = root.join("modprobe");
        let swaps = [
            (
                "/usr/sbin/modprobe",
                modprobe.to_string_lossy().into_owned(),
            ),
            ("/sys/", format!("{}/sys/", root.display())),
            ("/run/", format!("{}/run/", root.display())),
        ];
        let mut out = String::new();
        let mut rest = script.as_str();
        'scan: while !rest.is_empty() {
            for (from, to) in &swaps {
                if let Some(tail) = rest.strip_prefix(from) {
                    out.push_str(to);
                    rest = tail;
                    continue 'scan;
                }
            }
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        out
    }

    /// The emulated kernel: one GIP interface, xpad, and optionally xone-wired (accepting or refusing it).
    struct Sysfs {
        root: tempfile::TempDir,
        xone_accepts: bool,
    }
    impl Sysfs {
        fn new(xone_installed: bool, xone_accepts: bool) -> Self {
            let root = tempfile::tempdir().unwrap();
            let drivers = root.path().join("sys/bus/usb/drivers");
            std::fs::create_dir_all(drivers.join("xpad")).unwrap();
            if xone_installed {
                std::fs::create_dir_all(drivers.join("xone-wired")).unwrap();
            }
            std::fs::create_dir_all(root.path().join(format!("sys{DEVPATH}"))).unwrap();
            std::fs::create_dir_all(root.path().join("run")).unwrap();
            // modprobe fails exactly when xone is not installed (no module to load).
            let modprobe = root.path().join("modprobe");
            std::fs::write(
                &modprobe,
                format!("#!/bin/sh\nexit {}\n", u8::from(!xone_installed)),
            )
            .unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&modprobe, std::fs::Permissions::from_mode(0o755)).unwrap();
            let s = Self { root, xone_accepts };
            s.set_driver(Some("xpad"));
            s
        }
        fn drivers(&self) -> PathBuf {
            self.root.path().join("sys/bus/usb/drivers")
        }
        fn link(&self) -> PathBuf {
            self.root.path().join(format!("sys{DEVPATH}/driver"))
        }
        fn driver(&self) -> Option<String> {
            std::fs::read_link(self.link())
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        }
        fn set_driver(&self, driver: Option<&str>) {
            let _ = std::fs::remove_file(self.link());
            if let Some(d) = driver {
                std::os::unix::fs::symlink(self.drivers().join(d), self.link()).unwrap();
            }
        }
        fn markers(&self) -> Vec<String> {
            std::fs::read_dir(self.root.path().join("run"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }
        fn wrote(&self, file: &str) -> bool {
            std::fs::read_to_string(self.drivers().join(file)).is_ok_and(|s| s == KERNEL)
        }
        /// Deliver one uevent: run every matching rule's program, then apply what it wrote as the kernel would.
        /// Returns whether a rule ran and whether xpad was bound again (which emits the next "bind" event).
        fn deliver(&self, action: &str, driver: &str) -> (bool, bool, Writes) {
            for f in [
                "xpad/bind",
                "xpad/unbind",
                "xone-wired/bind",
                "xone-wired/unbind",
            ] {
                let _ = std::fs::remove_file(self.drivers().join(f));
            }
            if !self.xone_accepts && self.drivers().join("xone-wired").is_dir() {
                std::fs::create_dir_all(self.drivers().join("xone-wired/bind")).unwrap();
            }
            let event: BTreeMap<&str, &str> = [
                ("ACTION", action),
                ("SUBSYSTEM", "usb"),
                ("ENV{DEVTYPE}", "usb_interface"),
                ("DRIVER", driver),
                ("ATTR{bInterfaceClass}", "ff"),
                ("ATTR{bInterfaceSubClass}", "47"),
                ("ATTR{bInterfaceProtocol}", "d0"),
            ]
            .into_iter()
            .collect();
            let mut ran = false;
            for rule in rules() {
                let hit = rule.matches.iter().all(|(key, equal, alts)| {
                    let v = event.get(key.as_str()).copied().unwrap_or("");
                    alts.iter().any(|a| a == v) == *equal
                });
                if !hit || rule.run.is_empty() {
                    continue;
                }
                ran = true;
                let sh = if Path::new("/usr/bin/sh").exists() {
                    "/usr/bin/sh"
                } else {
                    "sh"
                };
                let out = Command::new(sh)
                    .arg("-c")
                    .arg(program(&rule.run, self.root.path()))
                    .env_clear()
                    .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
                    .output()
                    .unwrap();
                // A refused bind writes the shell's own "cannot create" line; a broken program is a test failure.
                let err = String::from_utf8_lossy(&out.stderr);
                assert!(
                    !["yntax error", "not found", "unexpected", "unterminated"]
                        .iter()
                        .any(|e| err.contains(e)),
                    "the RUN program is broken: {err}"
                );
            }
            let writes = Writes {
                unbind_xpad: self.wrote("xpad/unbind"),
                bind_xone: self.wrote("xone-wired/bind"),
                bind_xpad: self.wrote("xpad/bind"),
            };
            if self.xone_accepts && writes.bind_xone {
                self.set_driver(Some("xone-wired"));
            } else if writes.bind_xpad {
                self.set_driver(Some("xpad"));
            } else if writes.unbind_xpad {
                self.set_driver(None);
            }
            if !self.xone_accepts {
                let _ = std::fs::remove_dir(self.drivers().join("xone-wired/bind"));
            }
            (ran, writes.bind_xpad, writes)
        }
        /// Deliver `action` and every "bind" event the rule's own writes cause, at most `max` events. Returns the
        /// events delivered and the handover attempts (runs that unbound xpad).
        fn settle(&self, action: &str, max: usize) -> (usize, usize) {
            let (mut events, mut attempts) = (0, 0);
            let mut next = Some(action.to_owned());
            while let Some(action) = next.take() {
                if events == max {
                    break;
                }
                events += 1;
                let driver = self.driver().unwrap_or_default();
                let (_, rebound, writes) = self.deliver(&action, &driver);
                attempts += usize::from(writes.unbind_xpad);
                if rebound {
                    next = Some("bind".into());
                }
            }
            (events, attempts)
        }
    }
    #[derive(Debug, Default, PartialEq)]
    struct Writes {
        unbind_xpad: bool,
        bind_xone: bool,
        bind_xpad: bool,
    }

    #[test]
    fn an_accepted_handover_moves_the_interface_to_xone_once() {
        let sys = Sysfs::new(true, true);
        let (events, attempts) = sys.settle("bind", 8);
        assert_eq!((events, attempts), (1, 1));
        assert_eq!(sys.driver().as_deref(), Some("xone-wired"));
        assert!(sys.markers().is_empty(), "nothing is left in /run");
        // xone-wired's own bind event does not match: the rule is for interfaces xpad holds.
        let (ran, _, writes) = sys.deliver("bind", "xone-wired");
        assert!(!ran && writes == Writes::default());
    }

    #[test]
    fn without_xone_the_pad_stays_on_xpad_untouched() {
        let sys = Sysfs::new(false, false);
        let (ran, rebound, writes) = sys.deliver("bind", "xpad");
        assert!(ran, "the rule matches an xpad-held GIP interface");
        assert!(!rebound && writes == Writes::default(), "{writes:?}");
        assert_eq!(sys.driver().as_deref(), Some("xpad"));
    }

    #[test]
    fn a_refused_handover_is_tried_once_and_gives_the_pad_back_to_xpad() {
        // xone-wired refuses the interface (a GIP pad from a vendor xpad knows and xone does not): the fallback
        // binds xpad again, which is itself a "bind" event of an xpad-held GIP interface. Without a guard the rule
        // runs again, unbinds xpad again, and the pad drops off and comes back for as long as udev runs.
        let sys = Sysfs::new(true, false);
        let (events, attempts) = sys.settle("bind", 8);
        assert_eq!(
            attempts, 1,
            "one handover attempt per xpad bind, not an unbind/bind loop ({events} events)"
        );
        assert!(
            events <= 2,
            "the fallback's own bind event ends it: {events}"
        );
        assert_eq!(sys.driver().as_deref(), Some("xpad"));
        assert!(
            sys.markers().is_empty(),
            "the guard is consumed by the event it was set for: {:?}",
            sys.markers()
        );
        // A later bind (the pad replugged) is a new attempt, not suppressed by the earlier failure.
        let (_, attempts) = sys.settle("bind", 8);
        assert_eq!(attempts, 1);
    }

    #[test]
    fn a_coldplug_or_change_event_hands_over_a_pad_xpad_already_holds() {
        // udev's coldplug (`udevadm trigger --action=add`) and an operator's `udevadm trigger --action=change` replay
        // an interface xpad bound before the rule could run (or before xone was installed) as add/change carrying
        // DRIVER=xpad; no "bind" event ever comes for it, so a bind-only rule leaves the pad on xpad until a replug.
        for action in ["add", "change"] {
            let sys = Sysfs::new(true, true);
            let (ran, _, writes) = sys.deliver(action, "xpad");
            assert!(
                ran,
                "{action} of an xpad-held GIP interface runs the handover"
            );
            assert!(
                writes.unbind_xpad && writes.bind_xone,
                "{action}: {writes:?}"
            );
            assert_eq!(sys.driver().as_deref(), Some("xone-wired"), "{action}");
            // A refused replay still ends after the fallback's own bind event.
            let sys = Sysfs::new(true, false);
            let (events, attempts) = sys.settle(action, 8);
            assert_eq!((events, attempts), (2, 1), "{action}");
            assert!(sys.markers().is_empty());
        }
        // A real hotplug's add carries no DRIVER yet: nothing to do until xpad's bind event.
        let sys = Sysfs::new(true, true);
        sys.set_driver(None);
        let (ran, _, writes) = sys.deliver("add", "");
        assert!(!ran && writes == Writes::default());
    }

    #[test]
    fn an_event_whose_driver_is_no_longer_xpad_changes_nothing() {
        // On a hotplug udev may resolve DRIVER for the add event from sysfs once xpad has bound, so the add and the
        // following bind event both match. The first one hands over; the second (stale: DRIVER=xpad in its uevent, the
        // interface is xone-wired's now) must not unbind, bind or fall back again.
        let sys = Sysfs::new(true, true);
        let (_, _, first) = sys.deliver("add", "xpad");
        assert!(first.bind_xone);
        let (_, _, stale) = sys.deliver("bind", "xpad");
        assert_eq!(stale, Writes::default(), "stale event acted: {stale:?}");
        assert_eq!(sys.driver().as_deref(), Some("xone-wired"));
        assert!(sys.markers().is_empty());
    }
}

#[cfg(test)]
mod login_output_tests {
    use super::*;

    #[test]
    fn login_handoff_drains_real_remapped_releases_and_axes_before_old_sinks_retire() {
        use crate::router::{Output, Router};

        fn ledger(path: &Path) -> Vec<Event> {
            let bytes = std::fs::read(path).unwrap();
            let size = std::mem::size_of::<InputEvent>();
            assert_eq!(bytes.len() % size, 0);
            bytes
                .chunks_exact(size)
                .map(|bytes| {
                    // SAFETY: VirtualDevice::write serialized one initialized
                    // InputEvent into each complete ordinary-file record.
                    let event =
                        unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<InputEvent>()) };
                    Event::new(event.kind, event.code, event.value)
                })
                .collect()
        }

        let axes: BTreeMap<_, _> = [0, 1, 3, 4, 2, 5]
            .into_iter()
            .map(|code| {
                (
                    code,
                    Axis {
                        min: if code == 2 || code == 5 { 0 } else { -32768 },
                        max: if code == 2 || code == 5 { 255 } else { 32767 },
                        value: 0,
                    },
                )
            })
            .collect();
        // Ordinary files exercise the real serializer and inverse quirk map;
        // no evdev reader, uinput device or input grab is created.
        let device = Device {
            file: tempfile::tempfile().unwrap(),
            path: PathBuf::from("owned-inert-login-fixture"),
            name: "inert".into(),
            axes: axes.clone(),
            keys: vec![0x131],
            abs: BTreeMap::new(),
            id: InputId::default(),
            grabbed: false,
            remap: BTreeMap::from([(0x131, 0x130)]),
            unmap: BTreeMap::from([(0x130, 0x131)]),
            quirks: vec![],
        };
        let pad_file = tempfile::NamedTempFile::new().unwrap();
        let pointer_file = tempfile::NamedTempFile::new().unwrap();
        let mut pad = VirtualDevice {
            file: pad_file.reopen().unwrap(),
            name: "ordinary-file-pad".into(),
        };
        let mut pointer = VirtualDevice {
            file: pointer_file.reopen().unwrap(),
            name: "ordinary-file-pointer".into(),
        };
        let (mut cfg, legacy) = crate::config::tests::fixture();
        cfg.controller.global_capture_toggle = true;
        cfg.controller.window_zoom_chord = vec!["BTN_SELECT".into(), "BTN_START".into()];
        let mut router = Router::new(cfg, legacy, axes);
        router.analog_triggers = true;
        router.set_focus("app-capture", Some(("old-login".into(), 10)), false);
        let mut held = router.event(Event::new(EV_KEY, 0x130, 1), 1);
        for (code, value) in [
            (0, 23000),
            (1, -23000),
            (3, 18000),
            (4, -18000),
            (2, 255),
            (5, 255),
        ] {
            held.extend(router.event(Event::new(EV_ABS, code, value), 2));
        }
        held.extend(router.event(Event::new(EV_SYN, SYN_REPORT, 0), 2));
        router.cursor = true;
        held.extend(router.tick(0.02));
        // A pending global single must not turn into an action at retirement.
        held.extend(router.event(Event::new(EV_KEY, 0x13a, 1), 3));
        assert!(held.app.contains(&Event::new(EV_KEY, 0x130, 1)));
        assert!(held.pointer.contains(&Event::new(EV_KEY, 0x110, 1)));
        pad.write(&device.physical_events(&held.app)).unwrap();
        pointer.write(&held.pointer).unwrap();
        let neutral = router.reset();
        assert!(neutral.actions.is_empty());
        crate::runtime::drain_login_outputs(&device, &neutral, Some(&mut pad), Some(&mut pointer))
            .unwrap();

        let app = ledger(pad_file.path());
        let mouse = ledger(pointer_file.path());
        assert!(app.contains(&Event::new(EV_KEY, 0x131, 1)));
        assert_eq!(
            app.iter()
                .filter(|e| e.kind == EV_KEY && e.code == 0x131)
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            [1, 0]
        );
        assert!(!app.iter().any(|e| e.kind == EV_KEY && e.code == 0x130));
        for code in [0, 1, 3, 4, 2, 5] {
            let values = app
                .iter()
                .filter(|e| e.kind == EV_ABS && e.code == code)
                .map(|e| e.value)
                .collect::<Vec<_>>();
            assert!(
                values.iter().any(|v| *v != 0),
                "axis {code} was held before handoff"
            );
            assert_eq!(
                values.last(),
                Some(&0),
                "axis {code} neutral while old sink still exists"
            );
        }
        assert_eq!(
            mouse
                .iter()
                .filter(|e| e.kind == EV_KEY && e.code == 0x110)
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            [1, 0]
        );
        assert!(router.tick(1.0).actions.is_empty());
        drop(pad);
        drop(pointer);
        assert_eq!(
            ledger(pad_file.path()),
            app,
            "neutral writes preceded sink retirement"
        );
        assert_eq!(ledger(pointer_file.path()), mouse);

        // No existing outputs means no new sink and no new-focus forwarding.
        crate::runtime::drain_login_outputs(
            &device,
            &Output {
                actions: vec!["key:p".into()],
                ..neutral
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(ledger(pad_file.path()), app);
        assert_eq!(ledger(pointer_file.path()), mouse);
    }
}
