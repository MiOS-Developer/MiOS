// AI-hint: Linux evdev and uinput file descriptors: which nodes are controllers, each one's stable identity, its clone with rumble, the virtual pointer and keyboard, and the gates for private fixtures.
// AI-related: https://docs.kernel.org/input/uinput.html, https://docs.kernel.org/input/event-codes.html, https://docs.kernel.org/input/ff.html, usr/lib/udev/rules.d/71-mios-xbox-gip.rules (xbox_gip_rule_tests), usr/share/mios/mios.toml [keybindings.global.controller] (clone_ff_effects_max), [keybindings.global.controller.teleport]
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
/// answer only when the device IS the pad: its idVendor:idProduct must equal the node's own `vendor`:`product`.
/// Otherwise the USB device is a radio the pad talks through (a Bluetooth adapter that hci0 hangs under, the xone
/// wireless dongle its gip clients sit under), and its serial would give every pad of one model on that radio the same
/// id; the answer is then empty and the pad's own uniq names it. A matching USB device without a serial gives empty
/// rather than an ancestor's, because the next serial up belongs to a hub (a root hub's serial is its PCI address).
/// Empty too for a node with no USB ancestor (Bluetooth on a PCI controller, uinput) and when sysfs cannot be read.
/// xone's wired gip device sits under the USB interface the pad was handed over from, so xpad's and xone's nodes for
/// one wired pad reach the same USB device, and both report the pad's 045e:0b12.
pub fn usb_serial_under(sys: &Path, event: &std::ffi::OsStr, vendor: u16, product: u16) -> String {
    let (Ok(root), Ok(mut dir)) = (
        std::fs::canonicalize(sys),
        std::fs::canonicalize(sys.join("class/input").join(event).join("device")),
    ) else {
        return String::new();
    };
    let hex = |file: &str, dir: &Path| {
        std::fs::read_to_string(dir.join(file))
            .ok()
            .and_then(|s| u16::from_str_radix(s.trim(), 16).ok())
    };
    while dir.starts_with(&root) && dir != root {
        if dir.join("idVendor").is_file() {
            if hex("idVendor", &dir) != Some(vendor) || hex("idProduct", &dir) != Some(product) {
                return String::new();
            }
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
    id_refusal(id)
}
/// The exclusions the ids alone decide (EVIOCGID, or a HID device's HID_ID), whatever the node reports.
fn id_refusal(id: &InputId) -> Option<&'static str> {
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
// --- The pad's raw HID node. The grab (EVIOCGRAB) holds only the evdev node; hidraw has nothing like it. Steam Input
// and SDL's HIDAPI read a DualSense (and every pad Steam's udev rules tag uaccess) through its hidraw node, and they
// read this bridge's mios-vctl clone too: every press arrives twice, and the presses the bridge keeps for the desktop
// (Guide, the capture chords, cursor mode) reach the game anyway. While the bridge owns pads (exclusive_grab), udev
// (72-mios-input-hidraw.rules) asks `mios-inputd hidraw-claim` about each uaccess hidraw node and takes the session's
// access away from the ones that belong to a pad.

/// A sysfs capability mask (`capabilities/key`, `capabilities/abs`): hex words of the kernel's word size, most
/// significant first; the bits set. A word that is not hex reads as empty.
pub fn sysfs_mask_bits(mask: &str) -> Vec<u16> {
    let words: Vec<u64> = mask
        .split_whitespace()
        .rev()
        .map(|w| u64::from_str_radix(w, 16).unwrap_or(0))
        .collect();
    (0..words.len() * 64)
        .filter(|n| words[n / 64] & (1 << (n % 64)) != 0)
        .map(|n| n as u16)
        .collect()
}
/// The top-level Application collections of a HID report descriptor, as (usage page, usage), in order. Usage Page is
/// a global item (Push/Pop keep a stack of it); a 4-byte Usage carries its own page in its high half; local items end
/// at each main item. Long items are skipped; a truncated item ends the walk.
pub fn hid_applications(desc: &[u8]) -> Vec<(u16, u16)> {
    let (mut page, mut pages, mut usages, mut depth, mut out) =
        (0u16, vec![], vec![], 0usize, vec![]);
    let mut i = 0;
    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xfe {
            // Long item: size, tag, data.
            let size = desc.get(i + 1).copied().unwrap_or(0) as usize;
            i += 3 + size;
            continue;
        }
        let size = [0, 1, 2, 4][(prefix & 3) as usize];
        let Some(data) = desc.get(i + 1..i + 1 + size) else {
            break;
        };
        let value = data
            .iter()
            .rev()
            .fold(0u32, |v, b| (v << 8) | u32::from(*b));
        match (prefix >> 2) & 3 {
            0 => {
                match prefix >> 4 {
                    // Collection: depth 0 and type Application (1) is a top-level application.
                    0xa => {
                        if depth == 0 && value == 1 {
                            if let Some(&(p, u)) = usages.first() {
                                out.push((p, u));
                            }
                        }
                        depth += 1;
                    }
                    0xc => depth = depth.saturating_sub(1),
                    _ => {}
                }
                usages.clear();
            }
            1 => match prefix >> 4 {
                0 => page = value as u16,
                0xa => pages.push(page),
                0xb => page = pages.pop().unwrap_or(page),
                _ => {}
            },
            2 if prefix >> 4 == 0 => usages.push(if size == 4 {
                ((value >> 16) as u16, value as u16)
            } else {
                (page, value as u16)
            }),
            _ => {}
        }
        i += 1 + size;
    }
    out
}
/// Why this physical hidraw node is broker-owned, or None. `hid` is the node's HID device directory
/// (`/sys/class/hidraw/hidrawN/device`). When the device already has input nodes, they decide: only a controller the
/// bridge accepts (the same `refusal` as `Device::open`) is held back, so a flight stick or keyboard HID interface
/// stays readable. hid-playstation and hid-nintendo register
/// hidraw before their input nodes, so a device with none yet is decided by its report descriptor (a top-level Generic
/// Desktop Game Pad or Joystick application, ids not refused); the rules replay the hidraw node once an input node
/// exists, and the input nodes decide then.
pub fn hidraw_claim(hid: &Path) -> Option<String> {
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap_or_default();
    let hex = |p: PathBuf| u16::from_str_radix(read(p).trim(), 16).unwrap_or(0);
    let mut inputs: Vec<PathBuf> = std::fs::read_dir(hid.join("input"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("input"))
        })
        .collect();
    inputs.sort();
    if !inputs.is_empty() {
        return inputs.iter().find_map(|node| {
            let name = read(node.join("name")).trim().to_owned();
            if name.starts_with(VIRTUAL_PREFIX) || name.starts_with("mios-input-fixture-") {
                return None;
            }
            let id = InputId {
                bustype: hex(node.join("id/bustype")),
                vendor: hex(node.join("id/vendor")),
                product: hex(node.join("id/product")),
                ..InputId::default()
            };
            let keys = sysfs_mask_bits(&read(node.join("capabilities/key")));
            let abs = sysfs_mask_bits(&read(node.join("capabilities/abs")));
            refusal(&id, &keys, &abs).is_none().then(|| {
                format!(
                    "{name} ({:04x}:{:04x}) is a controller the bridge owns",
                    id.vendor, id.product
                )
            })
        });
    }
    // HID_ID=<bus>:<vendor, 8 hex>:<product, 8 hex>
    let uevent = read(hid.join("uevent"));
    let ids: Vec<u32> = uevent
        .lines()
        .find_map(|l| l.strip_prefix("HID_ID="))
        .map(|v| {
            v.split(':')
                .map(|x| u32::from_str_radix(x.trim(), 16).unwrap_or(0))
                .collect()
        })
        .unwrap_or_default();
    let id = InputId {
        bustype: ids.first().copied().unwrap_or(0) as u16,
        vendor: ids.get(1).copied().unwrap_or(0) as u16,
        product: ids.get(2).copied().unwrap_or(0) as u16,
        ..InputId::default()
    };
    if id_refusal(&id).is_some() {
        return None;
    }
    let desc = std::fs::read(hid.join("report_descriptor")).unwrap_or_default();
    hid_applications(&desc)
        .into_iter()
        .find(|&(page, usage)| page == 0x01 && (usage == 0x04 || usage == 0x05))
        .map(|(_, usage)| {
            format!(
                "report descriptor: Generic Desktop {} application ({:04x}:{:04x}), input nodes not registered yet",
                if usage == 0x05 { "Game Pad" } else { "Joystick" },
                id.vendor,
                id.product
            )
        })
}

/// Approved physical controller event identity for udev. A touch or motion node is owned only when its exact sysfs
/// input parent also registered a gamepad accepted by the same live bridge classifier as `Device::open`.
pub fn event_claim(syspath: &Path) -> Option<String> {
    let node = std::fs::canonicalize(syspath).ok()?;
    let name = node.file_name()?.to_str()?;
    if !["event", "js"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|byte| byte.is_ascii_digit()))
    }) {
        return None;
    }
    let inputs = node.parent()?.parent()?;
    for input in std::fs::read_dir(inputs).ok()?.flatten() {
        for entry in std::fs::read_dir(input.path()).ok()?.flatten() {
            let event = entry.file_name().to_string_lossy().into_owned();
            if event.starts_with("event")
                && event[5..].bytes().all(|byte| byte.is_ascii_digit())
                && Device::open(&Path::new("/dev/input").join(&event), false).is_ok()
            {
                return Some(format!("{name} belongs to approved controller {event}"));
            }
        }
    }
    None
}
// --- Force feedback (rumble) through the virtual pad clone. A game uploads, plays and erases effects on the clone; the
// kernel hands those to the clone's uinput owner (this bridge), which replays them on the grabbed physical pad.
// Codes: linux/input-event-codes.h and linux/uinput.h.
pub const EV_FF: u16 = 0x15;
const EV_UINPUT: u16 = 0x0101;
const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;
pub const FF_RUMBLE: u16 = 0x50;
pub const FF_PERIODIC: u16 = 0x51;
pub const FF_SINE: u16 = 0x5a;
pub const FF_CUSTOM: u16 = 0x5d;
pub const FF_GAIN: u16 = 0x60;
pub const FF_AUTOCENTER: u16 = 0x61;
/// FF_CNT: force-feedback capability bits are 0..0x80.
const FF_CNT: u16 = 0x80;
/// The kernel's `struct ff_effect`: type, id, direction, trigger (button, interval), replay (length, delay), then the
/// union of the effect kinds. The union is 32 bytes and 8-aligned on 64-bit Linux because ff_periodic_effect ends in a
/// user pointer (custom_data), so the struct is 48 bytes with the union at offset 16.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FfEffect {
    pub kind: u16,
    pub id: i16,
    pub direction: u16,
    pub trigger_button: u16,
    pub trigger_interval: u16,
    pub replay_length: u16,
    pub replay_delay: u16,
    pub params: FfParams,
}
/// The effect union's bytes, passed through as the game wrote them (apart from a periodic effect's custom data).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FfParams(pub [u8; 32]);
/// ff_periodic_effect: waveform at union offset 0; custom_len (u32) at 20 and custom_data (a pointer) at 24.
const PERIODIC_CUSTOM: std::ops::Range<usize> = 20..32;
impl FfEffect {
    /// An FF_RUMBLE effect (ff_rumble_effect: strong, then weak magnitude) lasting `length_ms`, id -1 (new).
    pub fn rumble(strong: u16, weak: u16, length_ms: u16) -> Self {
        let mut params = FfParams::default();
        params.0[..2].copy_from_slice(&strong.to_ne_bytes());
        params.0[2..4].copy_from_slice(&weak.to_ne_bytes());
        Self {
            kind: FF_RUMBLE,
            id: -1,
            replay_length: length_ms,
            params,
            ..Self::default()
        }
    }
    /// A periodic effect of `waveform` (FF_SINE ..., or FF_CUSTOM) at `magnitude`, id -1 (new).
    pub fn periodic(waveform: u16, magnitude: i16) -> Self {
        let mut params = FfParams::default();
        params.0[..2].copy_from_slice(&waveform.to_ne_bytes());
        params.0[4..6].copy_from_slice(&magnitude.to_ne_bytes());
        Self {
            kind: FF_PERIODIC,
            id: -1,
            params,
            ..Self::default()
        }
    }
    fn periodic_waveform(&self) -> Option<u16> {
        (self.kind == FF_PERIODIC).then(|| u16::from_ne_bytes([self.params.0[0], self.params.0[1]]))
    }
}
/// The kernel's `struct uinput_ff_upload`: the request, the reply and the effect (with the one it replaces).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UinputFfUpload {
    request_id: u32,
    retval: i32,
    effect: FfEffect,
    old: FfEffect,
}
/// The kernel's `struct uinput_ff_erase`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UinputFfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<FfEffect>() == 48);
    assert!(std::mem::size_of::<UinputFfUpload>() == 104);
    assert!(std::mem::size_of::<UinputFfErase>() == 12);
};
const EVIOCSFF: libc::c_ulong = ioc(1, b'E', 0x80, std::mem::size_of::<FfEffect>());
const EVIOCRMFF: libc::c_ulong = ioc(1, b'E', 0x81, std::mem::size_of::<libc::c_int>());
const EVIOCGEFFECTS: libc::c_ulong = read_ioctl(0x84, std::mem::size_of::<libc::c_int>());
const UI_SET_FFBIT: libc::c_ulong = ioc(1, b'U', 107, std::mem::size_of::<libc::c_int>());
const UI_BEGIN_FF_UPLOAD: libc::c_ulong = ioc(3, b'U', 200, std::mem::size_of::<UinputFfUpload>());
const UI_END_FF_UPLOAD: libc::c_ulong = ioc(1, b'U', 201, std::mem::size_of::<UinputFfUpload>());
const UI_BEGIN_FF_ERASE: libc::c_ulong = ioc(3, b'U', 202, std::mem::size_of::<UinputFfErase>());
const UI_END_FF_ERASE: libc::c_ulong = ioc(1, b'U', 203, std::mem::size_of::<UinputFfErase>());
/// What a clone offers a game: the physical pad's FF capability bits and min(its effect slots, `configured_max`,
/// FF_MAX_EFFECTS) effects. Nothing at all (the clone gets no EV_FF) when the pad has no force feedback this bridge
/// can drive or the count comes to 0 ([keybindings.global.controller].clone_ff_effects_max = 0 turns it off).
/// Nothing either for a pad no kernel driver drives (`kernel_driven` false: a uinput pad another program owns, such
/// as a streaming host's virtual pad): EVIOCSFF on such a node waits for that program's answer, up to the kernel's
/// uinput request timeout, and the serve loop must never block on another program. 32-bit builds offer none: the
/// struct layouts the rumble ioctls carry are asserted for 64-bit targets only.
pub fn clone_ff_plan(
    physical: Option<(Vec<u16>, u32)>,
    configured_max: u32,
    kernel_driven: bool,
) -> (Vec<u16>, u32) {
    let Some((bits, slots)) =
        physical.filter(|_| kernel_driven && cfg!(target_pointer_width = "64"))
    else {
        return (vec![], 0);
    };
    let bits: Vec<u16> = bits.into_iter().filter(|b| *b < FF_CNT).collect();
    let max = slots.min(configured_max).min(crate::config::FF_MAX_EFFECTS);
    if bits.is_empty() || max == 0 {
        (vec![], 0)
    } else {
        (bits, max)
    }
}
/// What a force-feedback link asks of the physical pad. The bridge's side is the grabbed evdev node (EVIOCSFF,
/// EVIOCRMFF, EV_FF writes); tests drive the bookkeeping through their own. Errors are errno values.
pub trait FfPhysical {
    /// EVIOCSFF. `effect.id` is -1 for a new effect or the physical id it replaces; returns the physical id.
    fn upload(&mut self, effect: &FfEffect) -> Result<i16, i32>;
    /// EVIOCRMFF (an erase also stops the effect).
    fn erase(&mut self, id: i16) -> Result<(), i32>;
    /// One EV_FF event: play (value = repeat count) or stop (0) an uploaded physical id, or FF_GAIN / FF_AUTOCENTER.
    fn event(&mut self, code: u16, value: i32) -> Result<(), i32>;
}
/// The bookkeeping between a clone's force-feedback effects and the physical pad they play on: clone effect id ->
/// physical effect id, the clone effects playing, whether the bridge holds the pad (INV-8: an effect never plays on a
/// pad another session owns) and whether the pad is still there. Pure, so every rule is tested without uinput.
#[derive(Debug)]
pub struct FfLink {
    max: usize,
    map: BTreeMap<i16, i16>,
    /// Every clone effect the game holds, as last uploaded (physical id field cleared): kept while the pad is not held,
    /// so its slots are freed then and the effects go back to the pad when it is held again.
    defs: BTreeMap<i16, FfEffect>,
    playing: BTreeSet<i16>,
    /// The FF_GAIN the game set, if it set one: undone (FF_GAIN_DEFAULT) whenever the pad leaves this clone, re-applied
    /// when it comes back, so a game that muted its pad never leaves the pad silent for anyone else.
    gain: Option<i32>,
    owned: bool,
    gone: bool,
}
/// The gain the kernel's force-feedback core gives a pad (ff-memless starts at 0xffff).
pub const FF_GAIN_DEFAULT: i32 = 0xffff;
impl FfLink {
    /// A link for a clone that offers `max` effects, starting owned (a clone exists only while its pad is held).
    pub fn new(max: usize) -> Self {
        Self {
            max,
            map: BTreeMap::new(),
            defs: BTreeMap::new(),
            playing: BTreeSet::new(),
            gain: None,
            owned: true,
            gone: false,
        }
    }
    pub fn max(&self) -> usize {
        self.max
    }
    /// The physical id a clone effect plays as.
    pub fn physical_id(&self, clone: i16) -> Option<i16> {
        self.map.get(&clone).copied()
    }
    /// A game uploaded (or updated) clone effect `effect.id`; the clone's UI_END_FF_UPLOAD answers with the result
    /// (Err(errno) becomes retval -errno). A new effect goes to the pad as new (id -1) and is remembered; an update
    /// keeps its mapped physical id. Refused: a clone id the kernel never assigns (negative), a custom waveform (its
    /// custom_data points into the game's memory, which a pad upload from this process must never dereference), a
    /// new effect beyond `max` (ENOSPC), any upload while the pad is not held (EBUSY) or gone (ENODEV).
    pub fn upload(&mut self, pad: &mut impl FfPhysical, effect: &FfEffect) -> Result<(), i32> {
        if self.gone {
            return Err(libc::ENODEV);
        }
        if effect.id < 0 || effect.periodic_waveform() == Some(FF_CUSTOM) {
            return Err(libc::EINVAL);
        }
        let mapped = self.physical_id(effect.id);
        if !self.defs.contains_key(&effect.id) && self.defs.len() >= self.max {
            return Err(libc::ENOSPC);
        }
        if !self.owned {
            return Err(libc::EBUSY);
        }
        let mut physical = *effect;
        physical.id = mapped.unwrap_or(-1);
        if physical.kind == FF_PERIODIC {
            physical.params.0[PERIODIC_CUSTOM].fill(0);
        }
        match pad.upload(&physical) {
            Ok(id) => {
                self.map.insert(effect.id, id);
                physical.id = -1;
                self.defs.insert(effect.id, physical);
                Ok(())
            }
            Err(errno) => {
                if errno == libc::ENODEV {
                    self.disconnect();
                }
                Err(errno)
            }
        }
    }
    /// A game erased clone effect `clone`. The clone's erase always succeeds (the effect is the game's); Err is a
    /// physical erase that failed, for the journal. An effect the pad never got (or a gone pad) needs no physical erase.
    pub fn erase(&mut self, pad: &mut impl FfPhysical, clone: i16) -> Result<(), i32> {
        self.playing.remove(&clone);
        self.defs.remove(&clone);
        let Some(id) = self.map.remove(&clone) else {
            return Ok(());
        };
        if self.gone {
            return Ok(());
        }
        pad.erase(id).inspect_err(|errno| {
            if *errno == libc::ENODEV {
                self.disconnect();
            }
        })
    }
    /// An EV_FF event the game wrote to the clone: play/stop of a clone effect goes to the pad as its physical id;
    /// FF_GAIN and FF_AUTOCENTER pass through. Nothing reaches a pad the bridge does not hold or that is gone, and an
    /// effect the pad never got is ignored.
    pub fn event(&mut self, pad: &mut impl FfPhysical, code: u16, value: i32) -> Result<(), i32> {
        if self.gone || !self.owned {
            return Ok(());
        }
        let target = if code == FF_GAIN || code == FF_AUTOCENTER {
            if code == FF_GAIN {
                self.gain = Some(value);
            }
            code
        } else {
            let Some(clone) = i16::try_from(code).ok() else {
                return Ok(());
            };
            let Some(id) = self
                .physical_id(clone)
                .and_then(|id| u16::try_from(id).ok())
            else {
                return Ok(());
            };
            if value > 0 {
                self.playing.insert(clone);
            } else {
                self.playing.remove(&clone);
            }
            id
        };
        pad.event(target, value).inspect_err(|errno| {
            if *errno == libc::ENODEV {
                self.disconnect();
            }
        })
    }
    /// The bridge gained or lost the physical pad (another session owns the seat while it is lost). Losing it stops
    /// every effect the clone started, so a rumble never runs on in a session that does not own the pad, erases the
    /// clone's effects from the pad so the session that owns it has every effect slot (ff-memless pads have 16, and a
    /// clone may offer as many), and puts back the default gain. Gaining it again uploads every effect the game still
    /// holds as new and re-applies the game's gain; an effect the pad refuses then is dropped from the map, so a later
    /// play of it is ignored. Err is the first request that failed.
    pub fn set_owned(&mut self, pad: &mut impl FfPhysical, owned: bool) -> Result<(), i32> {
        let (release, regain) = (self.owned && !owned, !self.owned && owned);
        self.owned = owned;
        if self.gone || !(release || regain) {
            return Ok(());
        }
        let mut first = Ok(());
        let mut note = |result: Result<(), i32>| {
            if let Err(errno) = result {
                first = first.and(Err(errno));
            }
        };
        if release {
            for clone in std::mem::take(&mut self.playing) {
                if let Some(id) = self
                    .physical_id(clone)
                    .and_then(|id| u16::try_from(id).ok())
                {
                    note(pad.event(id, 0));
                }
            }
            for (_, id) in std::mem::take(&mut self.map) {
                note(pad.erase(id));
            }
            if self.gain.is_some() {
                note(pad.event(FF_GAIN, FF_GAIN_DEFAULT));
            }
        } else {
            for (clone, effect) in &self.defs {
                match pad.upload(effect) {
                    Ok(id) => {
                        self.map.insert(*clone, id);
                    }
                    Err(errno) => note(Err(errno)),
                }
            }
            if let Some(gain) = self.gain {
                note(pad.event(FF_GAIN, gain));
            }
        }
        if first == Err(libc::ENODEV) {
            self.disconnect();
        }
        first
    }
    /// The physical pad is gone: forget every mapping; later uploads fail with ENODEV and nothing is sent.
    pub fn disconnect(&mut self) {
        self.map.clear();
        self.defs.clear();
        self.playing.clear();
        self.gone = true;
    }
    /// The clone is going away: erase every effect it uploaded to the physical pad (an erase also stops it) and put
    /// back the default gain if the game changed it while it held the pad.
    pub fn teardown(&mut self, pad: &mut impl FfPhysical) {
        if !self.gone {
            for id in self.map.values() {
                let _ = pad.erase(*id);
            }
            if self.owned && self.gain.is_some() {
                let _ = pad.event(FF_GAIN, FF_GAIN_DEFAULT);
            }
        }
        self.map.clear();
        self.defs.clear();
        self.playing.clear();
    }
}
/// UI_END_FF_UPLOAD's retval for an upload result: 0, or -errno.
fn ff_retval(result: Result<(), i32>) -> i32 {
    result.map_or_else(|errno| -errno, |()| 0)
}
fn errno_text(errno: i32) -> String {
    io::Error::from_raw_os_error(errno).to_string()
}
/// A rumble ioctl or write, retried a few times on EAGAIN or EINTR (a busy queue is not a failure); otherwise the
/// errno of the attempt.
fn retry_eagain<T>(mut op: impl FnMut() -> io::Result<T>) -> Result<T, i32> {
    let mut tries = 0;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) => {
                let errno = e.raw_os_error().unwrap_or(libc::EIO);
                if (errno == libc::EAGAIN || errno == libc::EINTR) && tries < 4 {
                    tries += 1;
                    continue;
                }
                return Err(errno);
            }
        }
    }
}
/// The grabbed physical pad as an FfPhysical: a duplicate of its read-write evdev descriptor.
struct PhysicalPad<'a>(&'a File);
impl FfPhysical for PhysicalPad<'_> {
    fn upload(&mut self, effect: &FfEffect) -> Result<i16, i32> {
        let fd = self.0.as_raw_fd();
        let mut sent = *effect;
        retry_eagain(|| ioctl_ptr(fd, EVIOCSFF, &mut sent))?;
        Ok(sent.id)
    }
    fn erase(&mut self, id: i16) -> Result<(), i32> {
        let fd = self.0.as_raw_fd();
        retry_eagain(|| ioctl_int(fd, EVIOCRMFF, i32::from(id)))
    }
    fn event(&mut self, code: u16, value: i32) -> Result<(), i32> {
        let event = InputEvent {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            kind: EV_FF,
            code,
            value,
        };
        // SAFETY: all InputEvent bytes (including timeval) are initialized; repr(C) has no padding on Linux input ABIs.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&event as *const InputEvent).cast::<u8>(),
                std::mem::size_of::<InputEvent>(),
            )
        };
        let mut file = self.0;
        retry_eagain(|| match file.write(bytes) {
            Ok(n) if n == bytes.len() => Ok(()),
            Ok(_) => Err(io::Error::other("short EV_FF write")),
            Err(e) => Err(e),
        })
    }
}
/// A force-feedback clone's link to its pad: a duplicate of the grabbed pad's descriptor (so the clone's teardown can
/// still erase what it uploaded) and the effect bookkeeping.
struct FfClone {
    physical: File,
    link: FfLink,
}
/// Every live force-feedback clone, by its own uinput descriptor. VirtualDevice keeps its two fields (its literal is
/// shared with the cfg(test) acceptance include), so the link lives beside it: clone_gamepad inserts the entry and
/// VirtualDevice's Drop removes it before the descriptor closes, so a key always names a live clone.
static FF_CLONES: std::sync::Mutex<BTreeMap<RawFd, FfClone>> =
    std::sync::Mutex::new(BTreeMap::new());
fn ff_clones() -> std::sync::MutexGuard<'static, BTreeMap<RawFd, FfClone>> {
    FF_CLONES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
/// At most this many reads of a clone's uinput queue per serve pass (64 events each): a game flooding it cannot stall
/// the loop; the rest is answered on the next pass.
const FF_READS_PER_PASS: usize = 4;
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
        // Read-write so the bridge can play the pad's force feedback (an EV_FF write); a node this user may only read
        // still routes, without rumble.
        let flags = libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        let file = if !fixture_only && crate::broker::client_enabled() {
            crate::broker::open_event(path, path, true)?
        } else {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(flags)
                .open(path)
            {
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EACCES | libc::EPERM | libc::EROFS)
                    ) =>
                {
                    OpenOptions::new()
                        .read(true)
                        .custom_flags(flags)
                        .open(path)?
                }
                opened => opened?,
            }
        };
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
            .map(|event| usb_serial_under(Path::new("/sys"), event, id.vendor, id.product))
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
    /// The pad's force feedback, when this bridge can drive it: its FF capability bits (EVIOCGBIT(EV_FF)) and how many
    /// effects it holds (EVIOCGEFFECTS). None without EV_FF or effect slots, and when the node is open read-only
    /// (playing an effect is a write).
    pub fn force_feedback(&self) -> Option<(Vec<u16>, u32)> {
        let fd = self.file.as_raw_fd();
        // SAFETY: F_GETFL only reads this descriptor's status flags.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || flags & libc::O_ACCMODE != libc::O_RDWR {
            return None;
        }
        if !codes(&bitset(fd, 0).ok()?).contains(&EV_FF) {
            return None;
        }
        let bits = codes(&bitset(fd, EV_FF as u8).ok()?);
        let mut slots: libc::c_int = 0;
        ioctl_ptr(fd, EVIOCGEFFECTS, &mut slots).ok()?;
        let slots = u32::try_from(slots).ok().filter(|n| *n > 0)?;
        (!bits.is_empty()).then_some((bits, slots))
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
        const SYN_DROPPED: u16 = 3;
        const MAX_READ_BATCHES: usize = 64;
        let size = std::mem::size_of::<InputEvent>();
        let mut bytes = vec![0u8; size * 64];
        let mut out = vec![];
        let mut dropped = false;
        for _ in 0..MAX_READ_BATCHES {
            let len = match self.file.read(&mut bytes) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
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
            for chunk in bytes[..len].chunks_exact(size) {
                // SAFETY: input_event is plain integers/timeval and read_unaligned
                // copies exactly one complete initialized kernel event.
                let e = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast::<InputEvent>()) };
                if e.kind == EV_SYN && e.code == SYN_DROPPED {
                    dropped = true;
                    continue;
                }
                let code = if e.kind == EV_KEY {
                    self.logical(e.code)
                } else {
                    e.code
                };
                out.push(Event::new(e.kind, code, e.value));
            }
            if len < bytes.len() {
                break;
            }
        }
        if dropped {
            // Evdev queue overflowed: resync logical key and axis state from the kernel
            // so held buttons/sticks never wedge after SYN_DROPPED.
            let (held, axes) = self.snapshot()?;
            out.clear();
            let mut seen_keys = BTreeSet::new();
            for &raw_key in &self.keys {
                let logical = self.logical(raw_key);
                if seen_keys.insert(logical) {
                    out.push(Event::new(
                        EV_KEY,
                        logical,
                        i32::from(held.contains(&logical)),
                    ));
                }
            }
            for (code, axis) in axes {
                out.push(Event::new(EV_ABS, code, axis.value));
            }
            out.push(Event::new(EV_SYN, SYN_REPORT, 0));
        }
        Ok(out)
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        self.release();
    }
}
/// A controller's own touchpad node (touchpad.rs). Never a controller itself: the bridge reads and grabs it while
/// owning the desktop seat, then mirrors real contacts to libinput's virtual touchpad.
pub struct TouchpadNode {
    file: File,
    pub path: PathBuf,
    x: AbsInfo,
    y: AbsInfo,
    pub slots: usize,
    grabbed: bool,
}

/// A sibling controller event node that must stay behind the broker's EVIOCGRAB (for example the DualSense motion
/// sensor). It is not projected to consumers; the virtual controller is the only public controller surface.
pub struct ExclusiveInputNode {
    file: File,
    pub path: PathBuf,
    grabbed: bool,
}
impl ExclusiveInputNode {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(path)?;
        Self::from_file(path, file)
    }
    pub fn open_for_controller(path: &Path, controller: &Path) -> io::Result<Self> {
        let file = if crate::broker::client_enabled() {
            crate::broker::open_event(path, controller, false)?
        } else {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(path)?
        };
        Self::from_file(path, file)
    }
    fn from_file(path: &Path, file: File) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        if name_of(fd)?.starts_with(VIRTUAL_PREFIX) {
            return Err(io::Error::other("refusing a virtual controller node"));
        }
        Ok(Self {
            file,
            path: path.into(),
            grabbed: false,
        })
    }
    pub fn grab(&mut self) -> io::Result<()> {
        ioctl_int(self.file.as_raw_fd(), ioc(1, b'E', 0x90, 4), 1)?;
        self.grabbed = true;
        Ok(())
    }
    pub fn grabbed(&self) -> bool {
        self.grabbed
    }
    pub fn release(&mut self) {
        if self.grabbed {
            let _ = ioctl_int(self.file.as_raw_fd(), ioc(1, b'E', 0x90, 4), 0);
            self.grabbed = false;
        }
    }
}
impl Drop for ExclusiveInputNode {
    fn drop(&mut self) {
        self.release();
    }
}
impl TouchpadNode {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(path)?;
        Self::from_file(path, file)
    }
    pub fn open_for_controller(path: &Path, controller: &Path) -> io::Result<Self> {
        let file = if crate::broker::client_enabled() {
            crate::broker::open_event(path, controller, false)?
        } else {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(path)?
        };
        Self::from_file(path, file)
    }
    fn from_file(path: &Path, file: File) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        if name_of(fd)?.starts_with(VIRTUAL_PREFIX) {
            return Err(io::Error::other("refusing a virtual touchpad: replay loop"));
        }
        let keys = codes(&bitset(fd, EV_KEY as u8)?);
        let abs = codes(&bitset(fd, EV_ABS as u8)?);
        let mut props = [0u8; 4];
        // EVIOCGPROP(len) = _IOC(_IOC_READ, 'E', 0x09, len).
        ioctl_ptr(fd, read_ioctl(0x09, props.len()), &mut props)?;
        if !crate::touchpad::is_touchpad(&keys, &abs, &codes(&props)) {
            return Err(io::Error::other("not a touchpad"));
        }
        let info = |code: u16| -> io::Result<AbsInfo> {
            let mut info = AbsInfo::default();
            ioctl_ptr(
                fd,
                read_ioctl(0x40 + code as u8, std::mem::size_of::<AbsInfo>()),
                &mut info,
            )?;
            Ok(info)
        };
        let slot = info(crate::touchpad::ABS_MT_SLOT).unwrap_or_default();
        Ok(Self {
            x: info(crate::touchpad::ABS_MT_POSITION_X)?,
            y: info(crate::touchpad::ABS_MT_POSITION_Y)?,
            slots: usize::try_from(slot.maximum + 1).unwrap_or(1).max(1),
            file,
            path: path.into(),
            grabbed: false,
        })
    }
    /// The touchpad's X range (minimum, maximum).
    pub fn x_range(&self) -> (i32, i32) {
        (self.x.minimum, self.x.maximum)
    }
    /// Device units per millimetre across X (`width_mm` when the driver reports no resolution).
    pub fn units_per_mm(&self, width_mm: u32) -> i32 {
        if self.x.resolution > 0 {
            self.x.resolution
        } else {
            ((self.x.maximum - self.x.minimum) / i32::try_from(width_mm.max(1)).unwrap_or(1)).max(1)
        }
    }
    pub fn grabbed(&self) -> bool {
        self.grabbed
    }
    pub fn grab(&mut self) -> io::Result<()> {
        ioctl_int(self.file.as_raw_fd(), ioc(1, b'E', 0x90, 4), 1)?;
        self.grabbed = true;
        Ok(())
    }
    pub fn release(&mut self) {
        if self.grabbed {
            let _ = ioctl_int(self.file.as_raw_fd(), ioc(1, b'E', 0x90, 4), 0);
            self.grabbed = false;
        }
    }
    /// Every event queued on this descriptor, raw codes (an empty Vec when none). While not grabbed the caller drops
    /// them: the desktop got the same events.
    pub fn read_events(&mut self) -> io::Result<Vec<Event>> {
        let size = std::mem::size_of::<InputEvent>();
        let mut bytes = vec![0u8; size * 64];
        let mut out = vec![];
        loop {
            let len = match self.file.read(&mut bytes) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(out),
                r => r?,
            };
            if len == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "touchpad removed",
                ));
            }
            for chunk in bytes[..len - len % size].chunks_exact(size) {
                // SAFETY: input_event is plain integers/timeval; read_unaligned copies one complete kernel event.
                let e = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast::<InputEvent>()) };
                out.push(Event::new(e.kind, e.code, e.value));
            }
            if len < bytes.len() {
                return Ok(out);
            }
        }
    }
}
impl Drop for TouchpadNode {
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
/// What a uinput device may carry besides its ids and key/axis capabilities: a physical path (UI_SET_PHYS; empty =
/// none) and force feedback (FF capability bits and the effects it offers; none unless both are non-empty/non-zero).
#[derive(Default)]
struct UinputExtras<'a> {
    phys: &'a str,
    /// INPUT_PROP_* bits (UI_SET_PROPBIT): a touchpad is a pointer, and a clickpad a button pad.
    props: &'a [u16],
    ff: &'a [u16],
    ff_effects_max: u32,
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
        let ff_effects_max = if extras.ff.is_empty() {
            0
        } else {
            extras.ff_effects_max
        };
        // A force-feedback device's owner reads the kernel's upload/erase requests and the games' EV_FF from it.
        let file = OpenOptions::new()
            .read(ff_effects_max > 0)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        if ff_effects_max > 0 {
            ioctl_int(fd, ioc(1, b'U', 100, 4), i32::from(EV_FF))?;
            for bit in extras.ff {
                ioctl_int(fd, UI_SET_FFBIT, i32::from(*bit))?;
            }
        }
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
        for prop in extras.props {
            // UI_SET_PROPBIT = _IOW('U', 110, int).
            ioctl_int(fd, ioc(1, b'U', 110, 4), i32::from(*prop))?;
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
            ff_effects_max,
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
    /// The virtual pad clone (mios-vctl-<eventN>) a captured app reads. When the pad has force feedback this bridge
    /// can drive and `ff_effects_max` ([keybindings.global.controller].clone_ff_effects_max) is not 0, the clone
    /// offers the pad's FF capabilities (see clone_ff_plan) and service_ff plays a game's effects on the pad. Rumble
    /// never costs the pad its clone: if the force-feedback setup fails, the clone is made without it.
    pub fn clone_gamepad(device: &Device, ff_effects_max: u32) -> io::Result<Self> {
        let name = format!(
            "{VIRTUAL_PREFIX}-{}",
            device
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        );
        let (ff, ff_max) = clone_ff_plan(
            device.force_feedback(),
            ff_effects_max,
            // A private test fixture pad is answered in-process by its test, so it never blocks the bridge.
            device.driver().is_some() || device.name.starts_with("mios-input-fixture-"),
        );
        if ff_max > 0 {
            if let Ok(physical) = device.file.try_clone() {
                let extras = UinputExtras {
                    ff: &ff,
                    ff_effects_max: ff_max,
                    ..UinputExtras::default()
                };
                let clone = Self::create_with(
                    &name,
                    device.id.raw(),
                    &device.keys,
                    &device.abs,
                    &[],
                    &extras,
                );
                if let Ok(clone) = clone {
                    ff_clones().insert(
                        clone.file.as_raw_fd(),
                        FfClone {
                            physical,
                            link: FfLink::new(ff_max as usize),
                        },
                    );
                    return Ok(clone);
                }
            }
        }
        Self::create(&name, device.id.raw(), &device.keys, &device.abs, &[])
    }
    /// How many force-feedback effects this clone offers (0: no rumble passthrough).
    pub fn ff_effects_max(&self) -> u32 {
        ff_clones().get(&self.file.as_raw_fd()).map_or(0, |clone| {
            u32::try_from(clone.link.max()).unwrap_or(u32::MAX)
        })
    }
    /// Answer the force-feedback requests games sent this clone: EVIOCSFF and EVIOCRMFF on its node arrive as
    /// EV_UINPUT UI_FF_UPLOAD / UI_FF_ERASE (each answered through UI_BEGIN_* / UI_END_*, the result as retval), and
    /// play, stop, gain and autocenter as EV_FF; each is replayed on the physical pad through the clone's FfLink.
    /// `owned`: the bridge holds the pad now (nothing plays on a pad another session owns; losing it stops what plays).
    /// Returns what failed, for the journal; nothing here may stop serve. A clone without force feedback answers
    /// nothing.
    pub fn service_ff(&mut self, owned: bool) -> Vec<String> {
        let fd = self.file.as_raw_fd();
        let mut clones = ff_clones();
        let Some(FfClone { physical, link }) = clones.get_mut(&fd) else {
            return vec![];
        };
        let mut pad = PhysicalPad(physical);
        let mut errors = vec![];
        if let Err(errno) = link.set_owned(&mut pad, owned) {
            errors.push(format!(
                "moving rumble effects with the pad (held: {owned}): {}",
                errno_text(errno)
            ));
        }
        let size = std::mem::size_of::<InputEvent>();
        let mut bytes = vec![0u8; size * 64];
        for _ in 0..FF_READS_PER_PASS {
            let len = match self.file.read(&mut bytes) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    errors.push(format!("reading force-feedback requests: {e}"));
                    break;
                }
            };
            if len % size != 0 {
                errors.push("partial uinput request".into());
                break;
            }
            for chunk in bytes[..len].chunks_exact(size) {
                // SAFETY: one complete initialized input_event per chunk, copied out unaligned.
                let e = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast::<InputEvent>()) };
                let result = match (e.kind, e.code) {
                    (EV_UINPUT, UI_FF_UPLOAD) => answer_upload(fd, e.value as u32, link, &mut pad),
                    (EV_UINPUT, UI_FF_ERASE) => answer_erase(fd, e.value as u32, link, &mut pad),
                    (EV_FF, code) => link.event(&mut pad, code, e.value).map_err(|errno| {
                        format!("EV_FF {code:#x}={}: {}", e.value, errno_text(errno))
                    }),
                    _ => Ok(()),
                };
                if let Err(why) = result {
                    errors.push(why);
                }
            }
            if len < bytes.len() {
                break;
            }
        }
        errors
    }
    /// A test clone over ordinary files: `requests` stands in for the uinput queue and `physical` for the pad's node.
    #[cfg(test)]
    pub(crate) fn with_ff_link(requests: File, physical: File, link: FfLink) -> Self {
        let clone = Self {
            file: requests,
            name: "mios-vctl-ff-test".into(),
        };
        ff_clones().insert(clone.file.as_raw_fd(), FfClone { physical, link });
        clone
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
    /// The Guide mirror of a controller's touchpad (touchpad.rs): `mios-vctl-touchpad-<eventN>`, a clickpad with
    /// touchpad::SLOTS slots over the controller touchpad's own ranges. Its resolution is the touchpad's, or, when the
    /// driver reports none (hid-playstation), `width_mm` across X so libinput measures gestures in real millimetres.
    /// udev (70-mios-input.rules) leaves it to libinput, unlike the virtual pads.
    pub fn touchpad(pad: &Path, source: &TouchpadNode, width_mm: u32) -> io::Result<Self> {
        use crate::touchpad as tp;
        let name = format!(
            "{VIRTUAL_PREFIX}-touchpad-{}",
            pad.file_name().unwrap_or_default().to_string_lossy()
        );
        let (x, y) = (source.x, source.y);
        let res = source.units_per_mm(width_mm);
        let axis = |a: AbsInfo, res: i32| AbsInfo {
            value: 0,
            minimum: a.minimum,
            maximum: a.maximum,
            fuzz: 0,
            flat: 0,
            resolution: res,
        };
        let yres = if y.resolution > 0 { y.resolution } else { res };
        let mut abs = BTreeMap::new();
        abs.insert(tp::ABS_X, axis(x, res));
        abs.insert(tp::ABS_Y, axis(y, yres));
        abs.insert(tp::ABS_MT_POSITION_X, axis(x, res));
        abs.insert(tp::ABS_MT_POSITION_Y, axis(y, yres));
        abs.insert(
            tp::ABS_MT_SLOT,
            AbsInfo {
                maximum: tp::SLOTS as i32 - 1,
                ..AbsInfo::default()
            },
        );
        abs.insert(
            tp::ABS_MT_TRACKING_ID,
            AbsInfo {
                maximum: 65535,
                ..AbsInfo::default()
            },
        );
        Self::create_with(
            &name,
            RawInputId {
                bustype: 6,
                vendor: 0,
                product: 0,
                version: 1,
            },
            &tp::KEYS,
            &abs,
            &[],
            &UinputExtras {
                props: &[tp::INPUT_PROP_POINTER, tp::INPUT_PROP_BUTTONPAD],
                ..UinputExtras::default()
            },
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
        // A force-feedback clone first erases what it uploaded to the physical pad (an erase also stops the effect).
        let link = ff_clones().remove(&self.file.as_raw_fd());
        if let Some(FfClone { physical, mut link }) = link {
            link.teardown(&mut PhysicalPad(&physical));
        }
        let _ = ioctl_int(self.file.as_raw_fd(), ioc(0, b'U', 2, 0), 0);
    }
}
/// One UI_FF_UPLOAD request: fetch the effect (UI_BEGIN_FF_UPLOAD), upload it to the pad through the link, and answer
/// (UI_END_FF_UPLOAD) with retval 0 or -errno so the game's EVIOCSFF returns. Err is for the journal.
fn answer_upload(
    fd: RawFd,
    request_id: u32,
    link: &mut FfLink,
    pad: &mut impl FfPhysical,
) -> Result<(), String> {
    let mut upload = UinputFfUpload {
        request_id,
        ..UinputFfUpload::default()
    };
    retry_eagain(|| ioctl_ptr(fd, UI_BEGIN_FF_UPLOAD, &mut upload))
        .map_err(|errno| format!("UI_BEGIN_FF_UPLOAD {request_id}: {}", errno_text(errno)))?;
    let result = link.upload(pad, &upload.effect);
    upload.retval = ff_retval(result);
    retry_eagain(|| ioctl_ptr(fd, UI_END_FF_UPLOAD, &mut upload))
        .map_err(|errno| format!("UI_END_FF_UPLOAD {request_id}: {}", errno_text(errno)))?;
    result.map_err(|errno| {
        format!(
            "upload of effect {} (type {:#x}) refused: {}",
            upload.effect.id,
            upload.effect.kind,
            errno_text(errno)
        )
    })
}
/// One UI_FF_ERASE request: fetch the clone effect id (UI_BEGIN_FF_ERASE), erase its physical effect, and answer
/// (UI_END_FF_ERASE). The clone's erase succeeds even when the pad's fails (Err, for the journal).
fn answer_erase(
    fd: RawFd,
    request_id: u32,
    link: &mut FfLink,
    pad: &mut impl FfPhysical,
) -> Result<(), String> {
    let mut erase = UinputFfErase {
        request_id,
        ..UinputFfErase::default()
    };
    retry_eagain(|| ioctl_ptr(fd, UI_BEGIN_FF_ERASE, &mut erase))
        .map_err(|errno| format!("UI_BEGIN_FF_ERASE {request_id}: {}", errno_text(errno)))?;
    let result = match i16::try_from(erase.effect_id) {
        Ok(clone) => link.erase(pad, clone),
        Err(_) => Err(libc::EINVAL),
    };
    erase.retval = 0;
    retry_eagain(|| ioctl_ptr(fd, UI_END_FF_ERASE, &mut erase))
        .map_err(|errno| format!("UI_END_FF_ERASE {request_id}: {}", errno_text(errno)))?;
    result.map_err(|errno| format!("erase of effect {}: {}", erase.effect_id, errno_text(errno)))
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
    let mut output = VirtualDevice::clone_gamepad(&input, 0).map_err(|e| e.to_string())?;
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

    fn sysfs_bits(mask: &str) -> Vec<u16> {
        sysfs_mask_bits(mask)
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
                ..UinputExtras::default()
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
    /// xone's under the gip adapter it creates there; plus a serial-less pad, a Bluetooth pad on a PCI controller, two
    /// DualSense pads behind a USB Bluetooth adapter that has a serial (btusb hangs hci0 under the adapter's
    /// interface), and two Xbox pads on an xone wireless dongle that has a serial.
    #[test]
    fn the_usb_serial_comes_from_the_first_usb_device_above_the_node() {
        let sys = tempfile::tempdir().unwrap();
        let root = sys.path();
        let dir = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let usb = |rel: &str, vendor: &str, product: &str, serial: Option<&str>| {
            std::fs::write(dir(rel).join("idVendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(dir(rel).join("idProduct"), format!("{product}\n")).unwrap();
            if let Some(serial) = serial {
                std::fs::write(dir(rel).join("serial"), format!("{serial}\n")).unwrap();
            }
        };
        let hub = "devices/pci0000:00/0000:00:08.1/0000:0b:00.3/usb3";
        usb(hub, "1d6b", "0003", Some("0000:0b:00.3"));
        let pad = format!("{hub}/3-4");
        usb(&pad, "045e", "0b12", Some(SERIAL));
        let bare = format!("{hub}/3-2");
        usb(&bare, "1209", "4d50", None);
        let bt = format!("{hub}/3-14");
        usb(&bt, "8087", "0026", Some("BTADAPTER0001"));
        let dongle = format!("{hub}/3-6");
        usb(&dongle, "045e", "02fe", Some("DONGLE000001"));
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
        node(
            "event20",
            &format!("{bt}/3-14:1.0/bluetooth/hci0/hci0:11/0005:054C:0CE6.0008/input/input44"),
        );
        node(
            "event21",
            &format!("{bt}/3-14:1.0/bluetooth/hci0/hci0:12/0005:054C:0CE6.0009/input/input45"),
        );
        node(
            "event22",
            &format!("{dongle}/3-6:1.0/gip1/gip1.0/input/input46"),
        );
        node(
            "event23",
            &format!("{dongle}/3-6:1.0/gip1/gip1.1/input/input47"),
        );
        let serial = |event: &str, vendor: u16, product: u16| {
            usb_serial_under(root, std::ffi::OsStr::new(event), vendor, product)
        };
        assert_eq!(serial("event16", 0x045e, 0x0b12), SERIAL, "xpad");
        assert_eq!(serial("event17", 0x045e, 0x0b12), SERIAL, "xone wired");
        assert_eq!(
            serial("event18", 0x1209, 0x4d50),
            "",
            "a pad without a serial never takes its root hub's"
        );
        assert_eq!(
            serial("event19", 0x045e, 0x0b13),
            "",
            "Bluetooth on a PCI controller has no USB device"
        );
        assert_eq!(
            serial("event20", 0x054c, 0x0ce6),
            "",
            "a pad behind a USB Bluetooth adapter never takes the adapter's serial"
        );
        assert_eq!(serial("event21", 0x054c, 0x0ce6), "", "second DualSense");
        assert_eq!(
            serial("event22", 0x045e, 0x0b12),
            "",
            "a pad on the xone wireless dongle never takes the dongle's serial"
        );
        assert_eq!(serial("event23", 0x045e, 0x0b12), "", "second dongle pad");
        assert_eq!(
            serial("event99", 0x045e, 0x0b12),
            "",
            "a node sysfs does not list"
        );
    }

    /// The radio case end to end: two DualSense pads with different uniq behind one USB Bluetooth adapter that has a
    /// serial must get different, strong ids from their uniq.
    #[test]
    fn two_pads_behind_one_radio_get_their_own_ids() {
        let order = [
            crate::config::IdentitySource::UsbSerial,
            crate::config::IdentitySource::Uniq,
            crate::config::IdentitySource::Phys,
        ];
        // usb_serial is what usb_serial_under now reports for both: empty, because the adapter is not the pad.
        let a = controller_identity(
            0x054c,
            0x0ce6,
            "a0:5a:5c:00:00:01",
            "",
            "hci0:11",
            Path::new("/x"),
            &order,
        );
        let b = controller_identity(
            0x054c,
            0x0ce6,
            "a0:5a:5c:00:00:02",
            "",
            "hci0:12",
            Path::new("/y"),
            &order,
        );
        assert_ne!(a.id, b.id);
        assert_eq!(a.source, "uniq");
        assert_eq!(a.strength, IdentityStrength::Strong);
    }
}

#[cfg(test)]
mod ff_tests {
    //! Rumble through the clone: the kernel ABI the bridge speaks, what a clone offers, the FfLink bookkeeping driven
    //! through a recording pad, service_ff over ordinary files, and the whole path over /dev/uinput (live).
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// A pad that records every request and hands out physical ids from 5 up (never equal to a clone id by chance).
    struct RecordingPad {
        uploads: Vec<FfEffect>,
        erased: Vec<i16>,
        events: Vec<(u16, i32)>,
        next: i16,
        fail_upload: Option<i32>,
    }
    impl RecordingPad {
        fn new() -> Self {
            Self {
                uploads: vec![],
                erased: vec![],
                events: vec![],
                next: 5,
                fail_upload: None,
            }
        }
    }
    impl FfPhysical for RecordingPad {
        fn upload(&mut self, effect: &FfEffect) -> Result<i16, i32> {
            self.uploads.push(*effect);
            if let Some(errno) = self.fail_upload {
                return Err(errno);
            }
            if effect.id >= 0 {
                return Ok(effect.id);
            }
            self.next += 1;
            Ok(self.next - 1)
        }
        fn erase(&mut self, id: i16) -> Result<(), i32> {
            self.erased.push(id);
            Ok(())
        }
        fn event(&mut self, code: u16, value: i32) -> Result<(), i32> {
            self.events.push((code, value));
            Ok(())
        }
    }
    /// Clone effect `clone_id` as the kernel hands it over: a rumble the game uploaded, id already assigned.
    fn effect(clone_id: i16, strong: u16) -> FfEffect {
        FfEffect {
            id: clone_id,
            ..FfEffect::rumble(strong, strong / 2, 200)
        }
    }

    #[test]
    fn the_force_feedback_structs_and_ioctls_match_the_kernel_abi() {
        use std::mem::{align_of, offset_of, size_of};
        assert_eq!((size_of::<FfEffect>(), align_of::<FfEffect>()), (48, 8));
        assert_eq!(offset_of!(FfEffect, id), 2);
        assert_eq!(offset_of!(FfEffect, trigger_button), 6);
        assert_eq!(offset_of!(FfEffect, replay_length), 10);
        assert_eq!(offset_of!(FfEffect, params), 16);
        assert_eq!(size_of::<UinputFfUpload>(), 104);
        assert_eq!(offset_of!(UinputFfUpload, retval), 4);
        assert_eq!(offset_of!(UinputFfUpload, effect), 8);
        assert_eq!(offset_of!(UinputFfUpload, old), 56);
        assert_eq!(size_of::<UinputFfErase>(), 12);
        assert_eq!(offset_of!(UinputFfErase, effect_id), 8);
        // The request numbers linux/input.h and linux/uinput.h give on 64-bit Linux (as strace prints them).
        assert_eq!(EVIOCSFF, 0x4030_4580);
        assert_eq!(EVIOCRMFF, 0x4004_4581);
        assert_eq!(EVIOCGEFFECTS, 0x8004_4584);
        assert_eq!(UI_SET_FFBIT, 0x4004_556b);
        assert_eq!(UI_BEGIN_FF_UPLOAD, 0xc068_55c8);
        assert_eq!(UI_END_FF_UPLOAD, 0x4068_55c9);
        assert_eq!(UI_BEGIN_FF_ERASE, 0xc00c_55ca);
        assert_eq!(UI_END_FF_ERASE, 0x400c_55cb);
        assert_eq!(
            read_ioctl(0x07, ID_STRING_LEN),
            0x8100_4507,
            "EVIOCGPHYS(256)"
        );
        assert_eq!(
            read_ioctl(0x08, ID_STRING_LEN),
            0x8100_4508,
            "EVIOCGUNIQ(256)"
        );
        let rumble = FfEffect::rumble(0x8000, 0x4000, 250);
        assert_eq!(
            rumble.params.0[..2],
            0x8000u16.to_ne_bytes(),
            "strong_magnitude"
        );
        assert_eq!(
            rumble.params.0[2..4],
            0x4000u16.to_ne_bytes(),
            "weak_magnitude"
        );
    }

    #[test]
    fn the_clone_offers_the_pads_force_feedback_capped_by_the_ssot() {
        // What ff-memless pads (xpad, xone, hid-playstation) report: rumble, periodic with its waveforms, gain.
        let memless = vec![
            FF_RUMBLE,
            FF_PERIODIC,
            0x58,
            0x59,
            FF_SINE,
            0x5b,
            0x5c,
            FF_GAIN,
        ];
        let pad = |slots| Some((memless.clone(), slots));
        assert_eq!(clone_ff_plan(pad(16), 16, true), (memless.clone(), 16));
        assert_eq!(
            clone_ff_plan(pad(16), 4, true),
            (memless.clone(), 4),
            "the SSOT caps it"
        );
        assert_eq!(
            clone_ff_plan(pad(2), 16, true),
            (memless.clone(), 2),
            "the pad's slots cap it"
        );
        assert_eq!(
            clone_ff_plan(pad(16), 0, true),
            (vec![], 0),
            "0 turns passthrough off"
        );
        assert_eq!(
            clone_ff_plan(None, 16, true),
            (vec![], 0),
            "a pad without force feedback"
        );
        assert_eq!(clone_ff_plan(Some((vec![], 16)), 16, true), (vec![], 0));
        assert_eq!(clone_ff_plan(pad(200), 200, true).1, 96, "FF_MAX_EFFECTS");
        assert_eq!(
            clone_ff_plan(Some((vec![FF_RUMBLE, 0x80, 0x3ff], 16)), 16, true).0,
            [FF_RUMBLE],
            "only force-feedback bits"
        );
        assert_eq!(
            clone_ff_plan(pad(16), 16, false),
            (vec![], 0),
            "a pad no kernel driver drives (another program's uinput pad) gets no passthrough"
        );
    }

    #[test]
    fn a_new_effect_is_uploaded_as_new_and_its_physical_id_remembered() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        assert_eq!(link.upload(&mut pad, &effect(0, 0x8000)), Ok(()));
        assert_eq!(pad.uploads.len(), 1);
        assert_eq!(pad.uploads[0].id, -1, "new on the pad");
        assert_eq!(pad.uploads[0].params, effect(0, 0x8000).params);
        assert_eq!(link.physical_id(0), Some(5));
        assert_eq!(ff_retval(Ok(())), 0);
    }

    #[test]
    fn an_update_keeps_its_mapped_physical_id() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.upload(&mut pad, &effect(1, 0x2000)).unwrap();
        assert_eq!(link.upload(&mut pad, &effect(0, 0xffff)), Ok(()));
        assert_eq!(
            pad.uploads[2].id, 5,
            "the update replaces physical effect 5"
        );
        assert_eq!(pad.uploads[2].params, effect(0, 0xffff).params);
        assert_eq!(
            (link.physical_id(0), link.physical_id(1)),
            (Some(5), Some(6))
        );
    }

    #[test]
    fn an_erase_removes_the_mapped_physical_effect() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.upload(&mut pad, &effect(1, 0x8000)).unwrap();
        assert_eq!(link.erase(&mut pad, 1), Ok(()));
        assert_eq!(pad.erased, [6]);
        assert_eq!(link.physical_id(1), None);
        assert_eq!(
            link.erase(&mut pad, 3),
            Ok(()),
            "an effect the pad never got"
        );
        assert_eq!(pad.erased, [6], "needs no physical erase");
    }

    #[test]
    fn play_and_stop_go_to_the_pad_as_its_ids_and_gain_passes_through() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.upload(&mut pad, &effect(1, 0x8000)).unwrap();
        for (code, value) in [
            (1, 3),
            (1, 0),
            (2, 1),
            (FF_GAIN, 0xc000),
            (FF_AUTOCENTER, 0),
        ] {
            assert_eq!(link.event(&mut pad, code, value), Ok(()));
        }
        assert_eq!(
            pad.events,
            [(6, 3), (6, 0), (FF_GAIN, 0xc000), (FF_AUTOCENTER, 0)],
            "clone 1 plays as 6; clone 2 was never uploaded"
        );
    }

    #[test]
    fn a_failed_physical_upload_is_the_clones_answer() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        pad.fail_upload = Some(libc::EINVAL);
        let result = link.upload(&mut pad, &effect(0, 0x8000));
        assert_eq!(result, Err(libc::EINVAL));
        assert_eq!(ff_retval(result), -libc::EINVAL, "UI_END_FF_UPLOAD retval");
        assert_eq!(link.physical_id(0), None);
        pad.fail_upload = None;
        assert_eq!(
            link.upload(&mut pad, &effect(0, 0x8000)),
            Ok(()),
            "a later upload still works"
        );
    }

    #[test]
    fn a_vanished_pad_clears_the_map_and_fails_pending_uploads() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.event(&mut pad, 0, 1).unwrap();
        pad.fail_upload = Some(libc::ENODEV);
        assert_eq!(link.upload(&mut pad, &effect(1, 0x8000)), Err(libc::ENODEV));
        assert_eq!(link.physical_id(0), None, "the map is dropped");
        let sent = (pad.uploads.len(), pad.events.len());
        assert_eq!(link.upload(&mut pad, &effect(2, 0x8000)), Err(libc::ENODEV));
        assert_eq!(link.event(&mut pad, 0, 1), Ok(()));
        assert_eq!(link.erase(&mut pad, 0), Ok(()));
        link.teardown(&mut pad);
        assert_eq!(
            (pad.uploads.len(), pad.events.len(), pad.erased.len()),
            (sent.0, sent.1, 0),
            "nothing more reaches a gone pad"
        );
    }

    #[test]
    fn the_clones_effect_limit_is_respected() {
        let (mut link, mut pad) = (FfLink::new(2), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.upload(&mut pad, &effect(1, 0x8000)).unwrap();
        assert_eq!(link.upload(&mut pad, &effect(2, 0x8000)), Err(libc::ENOSPC));
        assert_eq!(pad.uploads.len(), 2, "the pad is not asked");
        assert_eq!(
            link.upload(&mut pad, &effect(1, 0x1000)),
            Ok(()),
            "an update is not new"
        );
        link.erase(&mut pad, 0).unwrap();
        assert_eq!(
            link.upload(&mut pad, &effect(2, 0x8000)),
            Ok(()),
            "an erase frees a slot"
        );
    }

    #[test]
    fn a_custom_waveform_is_refused_and_periodic_custom_data_never_reaches_the_pad() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        let mut custom = FfEffect::periodic(FF_CUSTOM, 0x4000);
        custom.id = 0;
        custom.params.0[24..32].copy_from_slice(&0x7fff_0000_1000u64.to_ne_bytes());
        assert_eq!(link.upload(&mut pad, &custom), Err(libc::EINVAL));
        assert!(pad.uploads.is_empty());
        let mut sine = FfEffect::periodic(FF_SINE, 0x4000);
        sine.id = 0;
        sine.params.0[20..32].fill(0xab);
        assert_eq!(link.upload(&mut pad, &sine), Ok(()));
        assert_eq!(pad.uploads[0].params.0[20..32], [0; 12]);
        assert_eq!(pad.uploads[0].params.0[..20], sine.params.0[..20]);
    }

    #[test]
    fn losing_the_pad_stops_its_effects_and_refuses_new_ones_until_it_returns() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.event(&mut pad, 0, 1).unwrap();
        assert_eq!(link.set_owned(&mut pad, false), Ok(()));
        assert_eq!(
            pad.events,
            [(5, 1), (5, 0)],
            "the playing effect is stopped"
        );
        link.event(&mut pad, 0, 1).unwrap();
        assert_eq!(link.upload(&mut pad, &effect(1, 0x8000)), Err(libc::EBUSY));
        assert_eq!((pad.events.len(), pad.uploads.len()), (2, 1));
        link.set_owned(&mut pad, false).unwrap();
        assert_eq!(pad.events.len(), 2, "no second stop");
        link.set_owned(&mut pad, true).unwrap();
        link.event(&mut pad, 0, 1).unwrap();
        assert_eq!(
            pad.events.last(),
            Some(&(6, 1)),
            "the effect went back to the pad as new when it returned"
        );
    }

    #[test]
    fn losing_the_pad_frees_its_effect_slots_and_regaining_it_uploads_them_again() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.upload(&mut pad, &effect(1, 0x4000)).unwrap();
        assert_eq!(
            (link.physical_id(0), link.physical_id(1)),
            (Some(5), Some(6))
        );
        link.set_owned(&mut pad, false).unwrap();
        assert_eq!(
            pad.erased,
            [5, 6],
            "the session that owns the pad gets every slot"
        );
        assert_eq!((link.physical_id(0), link.physical_id(1)), (None, None));
        assert_eq!(
            link.upload(&mut pad, &effect(2, 0x8000)),
            Err(libc::EBUSY),
            "still refused while not held"
        );
        link.set_owned(&mut pad, true).unwrap();
        assert_eq!(
            pad.uploads.len(),
            4,
            "two uploads (the refusal never reaches the pad), two re-uploads"
        );
        assert!(
            pad.uploads[2..].iter().all(|e| e.id == -1),
            "re-uploaded as new"
        );
        assert_eq!(
            u16::from_ne_bytes([pad.uploads[2].params.0[0], pad.uploads[2].params.0[1]]),
            0x8000
        );
        assert_eq!(
            u16::from_ne_bytes([pad.uploads[3].params.0[0], pad.uploads[3].params.0[1]]),
            0x4000
        );
        assert_eq!(
            (link.physical_id(0), link.physical_id(1)),
            (Some(7), Some(8))
        );
        link.event(&mut pad, 1, 1).unwrap();
        assert_eq!(pad.events.last(), Some(&(8, 1)));
    }

    #[test]
    fn an_effect_the_pad_refuses_on_return_is_dropped_not_played_as_a_stale_id() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.upload(&mut pad, &effect(0, 0x8000)).unwrap();
        link.set_owned(&mut pad, false).unwrap();
        pad.fail_upload = Some(libc::ENOSPC);
        assert_eq!(link.set_owned(&mut pad, true), Err(libc::ENOSPC));
        assert_eq!(link.physical_id(0), None);
        let sent = pad.events.len();
        link.event(&mut pad, 0, 1).unwrap();
        assert_eq!(pad.events.len(), sent, "nothing plays the erased id 5");
    }

    #[test]
    fn a_games_gain_never_outlives_its_hold_on_the_pad() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.teardown(&mut pad);
        assert!(
            pad.events.is_empty(),
            "no gain written when the game never set one"
        );
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        link.event(&mut pad, FF_GAIN, 0).unwrap();
        link.set_owned(&mut pad, false).unwrap();
        assert_eq!(
            pad.events.last(),
            Some(&(FF_GAIN, FF_GAIN_DEFAULT)),
            "released: default gain"
        );
        link.set_owned(&mut pad, true).unwrap();
        assert_eq!(
            pad.events.last(),
            Some(&(FF_GAIN, 0)),
            "back: the game's gain"
        );
        link.teardown(&mut pad);
        assert_eq!(
            pad.events.last(),
            Some(&(FF_GAIN, FF_GAIN_DEFAULT)),
            "torn down: default gain"
        );
    }

    #[test]
    fn teardown_erases_every_effect_the_clone_uploaded() {
        let (mut link, mut pad) = (FfLink::new(16), RecordingPad::new());
        for clone in [0, 1, 2] {
            link.upload(&mut pad, &effect(clone, 0x8000)).unwrap();
        }
        link.erase(&mut pad, 1).unwrap();
        link.teardown(&mut pad);
        assert_eq!(pad.erased, [6, 5, 7]);
        assert_eq!(link.physical_id(0), None);
    }

    /// service_ff over ordinary files (the queue a game filled, the pad's node): a queued play and FF_GAIN reach the
    /// pad as its own id and the gain, a play of an effect the pad never got writes nothing, and losing the pad stops
    /// what plays. Uploads and erases need a real uinput queue (the live test).
    #[test]
    fn queued_plays_reach_the_pad_as_its_own_ids() {
        let dir = tempfile::tempdir().unwrap();
        let (queue, node) = (dir.path().join("uinput"), dir.path().join("pad"));
        let mut game = VirtualDevice::acceptance_file(&queue).unwrap();
        game.write(&[
            Event::new(EV_FF, 0, 1),
            Event::new(EV_FF, 3, 1),
            Event::new(EV_FF, FF_GAIN, 0xc000),
        ])
        .unwrap();
        let mut link = FfLink::new(16);
        link.upload(&mut RecordingPad::new(), &effect(0, 0x8000))
            .unwrap();
        let mut clone = VirtualDevice::with_ff_link(
            File::open(&queue).unwrap(),
            File::create(&node).unwrap(),
            link,
        );
        assert_eq!(clone.ff_effects_max(), 16);
        assert_eq!(clone.service_ff(true), Vec::<String>::new());
        assert_eq!(
            acceptance_events(&node).unwrap(),
            [Event::new(EV_FF, 5, 1), Event::new(EV_FF, FF_GAIN, 0xc000)]
        );
        game.write(&[Event::new(EV_FF, 0, 1)]).unwrap();
        // On release the effect is also erased from the pad (EVIOCRMFF): an ordinary file answers ENOTTY, which is
        // reported for the journal and changes nothing else.
        assert_eq!(
            clone.service_ff(false),
            [format!(
                "moving rumble effects with the pad (held: false): {}",
                std::io::Error::from_raw_os_error(libc::ENOTTY)
            )]
        );
        assert_eq!(
            acceptance_events(&node).unwrap()[2..],
            [
                Event::new(EV_FF, 5, 0),
                Event::new(EV_FF, FF_GAIN, FF_GAIN_DEFAULT)
            ],
            "stopped and the default gain back on release; the later play is dropped"
        );
    }

    #[derive(Debug, PartialEq)]
    enum Seen {
        Upload(FfEffect),
        Erase(u32),
        Play(u16, i32),
    }
    /// The fixture pad's side of force feedback: answer every upload and erase (retval 0) and record what arrived.
    fn answer_as_pad(mut queue: File, stop: Arc<AtomicBool>, seen: Arc<Mutex<Vec<Seen>>>) {
        let fd = queue.as_raw_fd();
        let size = std::mem::size_of::<InputEvent>();
        let mut bytes = vec![0u8; size * 16];
        while !stop.load(Ordering::Relaxed) {
            let Ok(n) = queue.read(&mut bytes) else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            for chunk in bytes[..n].chunks_exact(size) {
                // SAFETY: one complete kernel input_event per chunk.
                let e = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast::<InputEvent>()) };
                match (e.kind, e.code) {
                    (EV_UINPUT, UI_FF_UPLOAD) => {
                        let mut up = UinputFfUpload {
                            request_id: e.value as u32,
                            ..UinputFfUpload::default()
                        };
                        ioctl_ptr(fd, UI_BEGIN_FF_UPLOAD, &mut up).unwrap();
                        seen.lock().unwrap().push(Seen::Upload(up.effect));
                        ioctl_ptr(fd, UI_END_FF_UPLOAD, &mut up).unwrap();
                    }
                    (EV_UINPUT, UI_FF_ERASE) => {
                        let mut erase = UinputFfErase {
                            request_id: e.value as u32,
                            ..UinputFfErase::default()
                        };
                        ioctl_ptr(fd, UI_BEGIN_FF_ERASE, &mut erase).unwrap();
                        seen.lock().unwrap().push(Seen::Erase(erase.effect_id));
                        ioctl_ptr(fd, UI_END_FF_ERASE, &mut erase).unwrap();
                    }
                    (EV_FF, code) => seen.lock().unwrap().push(Seen::Play(code, e.value)),
                    _ => {}
                }
            }
        }
    }

    /// Live: a game's rumble on the clone reaches the grabbed pad. A private uinput pad with FF_RUMBLE (its requests
    /// answered by a thread that records them) is opened, grabbed and cloned as the bridge does; a game thread uploads
    /// a rumble on the clone's node, plays it and erases it while this thread runs service_ff. Skips without a
    /// writable /dev/uinput.
    #[test]
    fn a_games_rumble_on_the_clone_reaches_the_grabbed_pad() {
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
            "mios-input-fixture-rumble",
            RawInputId {
                bustype: 3,
                vendor: 0x1209,
                product: 2,
                version: 1,
            },
            &keys,
            &abs,
            &[],
            &UinputExtras {
                ff: &[FF_RUMBLE],
                ff_effects_max: 4,
                ..UinputExtras::default()
            },
        )
        .unwrap();
        let (stop, seen) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(vec![])),
        );
        let answering = std::thread::spawn({
            let (queue, stop, seen) = (pad.file.try_clone().unwrap(), stop.clone(), seen.clone());
            move || answer_as_pad(queue, stop, seen)
        });
        let mut device = Device::open(&enumerated(&pad), true).unwrap();
        device.grab().unwrap();
        let (bits, slots) = device
            .force_feedback()
            .expect("the fixture pad has force feedback");
        assert!(bits.contains(&FF_RUMBLE), "{bits:?}");
        assert_eq!(slots, 4);
        let mut clone = VirtualDevice::clone_gamepad(&device, 16).unwrap();
        assert_eq!(clone.ff_effects_max(), 4, "capped by the pad's own slots");
        let node = enumerated(&clone);
        let game = std::thread::spawn(move || -> Result<i16, String> {
            let node = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_CLOEXEC)
                .open(node)
                .map_err(|e| e.to_string())?;
            let mut rumble = FfEffect::rumble(0x8000, 0x4000, 300);
            ioctl_ptr(node.as_raw_fd(), EVIOCSFF, &mut rumble)
                .map_err(|e| format!("EVIOCSFF: {e}"))?;
            let id = u16::try_from(rumble.id).map_err(|_| format!("clone id {}", rumble.id))?;
            PhysicalPad(&node).event(id, 1).map_err(errno_text)?;
            ioctl_int(node.as_raw_fd(), EVIOCRMFF, i32::from(rumble.id))
                .map_err(|e| format!("EVIOCRMFF: {e}"))?;
            Ok(rumble.id)
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        while !game.is_finished() && Instant::now() < deadline {
            assert_eq!(clone.service_ff(true), Vec::<String>::new());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            game.is_finished(),
            "the game's requests were never answered"
        );
        let clone_id = game.join().unwrap().unwrap();
        assert!(clone_id >= 0);
        drop(clone);
        stop.store(true, Ordering::Relaxed);
        answering.join().unwrap();
        let seen = seen.lock().unwrap();
        let uploaded = seen
            .iter()
            .find_map(|s| match s {
                Seen::Upload(e) => Some(*e),
                _ => None,
            })
            .expect("the upload reached the pad");
        assert_eq!(uploaded.kind, FF_RUMBLE);
        assert_eq!(
            uploaded.params.0[..4],
            FfEffect::rumble(0x8000, 0x4000, 300).params.0[..4]
        );
        assert_eq!(uploaded.replay_length, 300);
        let physical = u16::try_from(uploaded.id).unwrap();
        assert!(seen.contains(&Seen::Play(physical, 1)), "{seen:?}");
        assert!(seen.contains(&Seen::Erase(u32::from(physical))), "{seen:?}");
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
    fn a_preloaded_xone_transport_is_not_enough_if_either_probe_fails() {
        for module in ["xone_gip_gamepad", "xone_wired"] {
            let sys = Sysfs::new(true, true);
            // The transport still exists in sysfs, but one module probe fails
            // (e.g. the gamepad driver is missing or its signature is rejected).
            std::fs::write(
                sys.root.path().join("modprobe"),
                format!("#!/bin/sh\nfor arg; do [ \"$arg\" != {module} ] || exit 1; done\n"),
            )
            .unwrap();
            for action in ["add", "change", "bind"] {
                let (ran, rebound, writes) = sys.deliver(action, "xpad");
                assert!(ran && !rebound, "{module}/{action}");
                assert_eq!(writes, Writes::default(), "{module}/{action}");
                assert_eq!(sys.driver().as_deref(), Some("xpad"));
                assert!(sys.markers().is_empty());
            }
        }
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

#[cfg(test)]
mod hidraw_claim_tests {
    //! Which raw HID nodes udev keeps the session off while the bridge owns the pads (72-mios-input-hidraw.rules).
    use super::*;

    /// The start of a DualSense's report descriptor: Generic Desktop, Game Pad, Collection (Application), its first
    /// report's axes, then End Collection.
    const DUALSENSE: &[u8] = &[
        0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0x85, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26,
        0xff, 0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x02, 0xc0,
    ];
    /// A flight stick: Generic Desktop, Joystick.
    const STICK: &[u8] = &[
        0x05, 0x01, 0x09, 0x04, 0xa1, 0x01, 0x09, 0x30, 0x81, 0x02, 0xc0,
    ];
    /// A keyboard, a Consumer Control and a vendor application: none of them a pad.
    const KEYBOARD: &[u8] = &[
        0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x81, 0x02, 0xc0,
        0x05, 0x0c, 0x09, 0x01, 0xa1, 0x01, 0xc0, 0x06, 0x00, 0xff, 0x09, 0x01, 0xa1, 0x01, 0xc0,
    ];

    #[test]
    fn report_descriptor_applications_follow_the_hid_item_rules() {
        assert_eq!(hid_applications(DUALSENSE), [(0x01, 0x05)]);
        assert_eq!(
            hid_applications(KEYBOARD),
            [(0x01, 0x06), (0x0c, 0x01), (0xff00, 0x01)]
        );
        // A nested (physical) collection is not an application; the next top-level one after both End Collections is.
        assert_eq!(
            hid_applications(&[
                0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0x09, 0x01, 0xa1, 0x00, 0xc0, 0xc0, 0x09, 0x04,
                0xa1, 0x01, 0xc0
            ]),
            [(0x01, 0x05), (0x01, 0x04)]
        );
        // Pop restores the pushed Usage Page.
        assert_eq!(
            hid_applications(&[0x05, 0x01, 0xa4, 0x05, 0x0c, 0xb4, 0x09, 0x05, 0xa1, 0x01, 0xc0]),
            [(0x01, 0x05)]
        );
        // A 4-byte Usage names its own page (0x0001:0x0005), whatever the Usage Page item says.
        assert_eq!(
            hid_applications(&[0x05, 0x0c, 0x0b, 0x05, 0x00, 0x01, 0x00, 0xa1, 0x01, 0xc0]),
            [(0x01, 0x05)]
        );
        // A long item is skipped whole; a truncated item ends the walk.
        assert_eq!(
            hid_applications(&[
                0xfe, 0x02, 0x10, 0xaa, 0xbb, 0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, 0xc0
            ]),
            [(0x01, 0x05)]
        );
        assert_eq!(hid_applications(&[0x05, 0x01, 0x09, 0x05, 0xa1]), []);
        // Usages before a main item that is not a Collection never name a later application.
        assert_eq!(
            hid_applications(&[0x05, 0x01, 0x09, 0x05, 0x81, 0x02, 0xa1, 0x01, 0xc0]),
            []
        );
    }

    /// A HID device directory as sysfs shows it: uevent (HID_ID), report_descriptor and input/inputN nodes with name,
    /// id/* and capabilities/{key,abs}.
    struct Hid(tempfile::TempDir);
    impl Hid {
        fn new(hid_id: &str, desc: &[u8]) -> Self {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(
                d.path().join("uevent"),
                format!("DRIVER=hid-generic\nHID_ID={hid_id}\nHID_NAME=pad\n"),
            )
            .unwrap();
            std::fs::write(d.path().join("report_descriptor"), desc).unwrap();
            Self(d)
        }
        fn input(
            &self,
            n: u32,
            name: &str,
            vendor: &str,
            product: &str,
            key: &str,
            abs: &str,
        ) -> &Self {
            let p = self.0.path().join(format!("input/input{n}"));
            std::fs::create_dir_all(p.join("id")).unwrap();
            std::fs::create_dir_all(p.join("capabilities")).unwrap();
            std::fs::write(p.join("name"), format!("{name}\n")).unwrap();
            std::fs::write(p.join("id/bustype"), "0005\n").unwrap();
            std::fs::write(p.join("id/vendor"), format!("{vendor}\n")).unwrap();
            std::fs::write(p.join("id/product"), format!("{product}\n")).unwrap();
            std::fs::write(p.join("capabilities/key"), format!("{key}\n")).unwrap();
            std::fs::write(p.join("capabilities/abs"), format!("{abs}\n")).unwrap();
            self
        }
        fn claim(&self) -> Option<String> {
            hidraw_claim(self.0.path())
        }
    }
    const PAD_KEY: &str = "7fdb000000000000 0 0 0 0";
    const PAD_ABS: &str = "3003f";

    #[test]
    fn a_dualsense_raw_node_is_the_bridges_before_and_after_its_input_nodes_register() {
        // hid-playstation registers hidraw first: no input nodes yet, so the descriptor's Game Pad decides.
        let ds = Hid::new("0005:0000054C:00000CE6", DUALSENSE);
        assert!(ds
            .claim()
            .is_some_and(|w| w.contains("Game Pad") && w.contains("054c:0ce6")));
        // Then its three input nodes: the touchpad and the motion sensors are refused, the gamepad node is owned.
        ds.input(
            14,
            "DualSense Wireless Controller Touchpad",
            "054c",
            "0ce6",
            "2420 10000 0 0 0 0",
            "260800000000003",
        )
        .input(
            15,
            "DualSense Wireless Controller Motion Sensors",
            "054c",
            "0ce6",
            "0",
            "3f",
        );
        assert_eq!(
            ds.claim(),
            None,
            "touchpad and motion sensors alone are not a pad the bridge owns"
        );
        ds.input(
            13,
            "DualSense Wireless Controller",
            "054c",
            "0ce6",
            PAD_KEY,
            PAD_ABS,
        );
        assert!(ds
            .claim()
            .is_some_and(|w| w.starts_with("DualSense Wireless Controller (054c:0ce6)")));
    }

    #[test]
    fn a_raw_node_the_bridge_does_not_own_stays_readable() {
        // A flight stick: Joystick in its descriptor, but its input node has no BTN_SOUTH, so the bridge leaves it
        // alone and Steam keeps its hidraw node. Its input node overrides the descriptor.
        let stick = Hid::new("0003:0000044F:0000B10A", STICK);
        assert!(
            stick.claim().is_some(),
            "no input node yet: the Joystick application decides"
        );
        stick.input(
            3,
            "T.16000M",
            "044f",
            "b10a",
            "fff00000000 0 0 0 0",
            "30063",
        );
        assert_eq!(stick.claim(), None);
        // A keyboard's HID interface, and the OBINS keyboard whose auxiliary interface reports a joystick.
        assert_eq!(Hid::new("0003:0000046D:0000C33F", KEYBOARD).claim(), None);
        assert_eq!(Hid::new("0003:000004D9:0000A293", STICK).claim(), None);
        // The bridge's own clone and the fixture pads are never a reason, even with the pad's shape.
        let clone = Hid::new("0006:0000054C:00000CE6", DUALSENSE);
        clone.input(20, "mios-vctl-event13", "054c", "0ce6", PAD_KEY, PAD_ABS);
        clone.input(
            21,
            "mios-input-fixture-dualsense",
            "054c",
            "0ce6",
            PAD_KEY,
            PAD_ABS,
        );
        assert_eq!(clone.claim(), None);
        // Unreadable sysfs is not a claim.
        assert_eq!(hidraw_claim(Path::new("/nonexistent/hid")), None);
    }
}
