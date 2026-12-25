// AI-hint: Performs one computer-use input action: picks the desktop portal, a virtual uinput device or the running Hyprland compositor, sends the pointer or key events and prints a receipt.
// AI-related: usr/libexec/mios/mios-computer-use, src/mios-rs/mios-runtime/src/port/cu_base.rs, src/mios-rs/mios-runtime/src/port/cu_portal.rs
use super::{
    cu_base::{cu, desktop, env, have_wayland, screen_size, PROG},
    cu_portal::InputPortal,
};
use crate::support::{run, Json, Outcome};
use std::{
    ffi::CStr,
    fs::{File, OpenOptions},
    io::Write,
    mem::size_of,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[];

const HYPRLAND: &str = "HYPRLAND_INSTANCE_SIGNATURE";

/// `[computer_use].input_backend`; `auto` is the portal on GNOME and KDE and uinput elsewhere.
fn input_backend() -> String {
    let wanted = cu("input_backend").unwrap_or_else(|| "auto".into());
    if wanted != "auto" {
        return wanted;
    }
    let desktop = desktop();
    let portal = ["gnome", "kde", "plasma"]
        .iter()
        .any(|d| desktop.contains(d));
    if portal && have_wayland() {
        "portal".into()
    } else {
        "uinput".into()
    }
}

/// Perform one of `cu_base::INPUT_ACTIONS` and print its receipt.
pub fn do_input(action: &str, args: &[String]) -> Outcome<i32> {
    let receipt = perform(action, args, &input_backend(), HyprPointer::open)?;
    println!("{}", receipt.dumps(false, true));
    Ok(0)
}

fn perform(
    action: &str,
    args: &[String],
    backend: &str,
    session: impl Fn() -> Outcome<Option<HyprPointer>>,
) -> Outcome<Json> {
    if !["portal", "uinput"].contains(&backend) {
        return Err(format!("unknown input_backend '{backend}' (auto|portal|uinput)").into());
    }
    let portal = (backend == "portal").then(InputPortal::open);
    // The compositor moves the pointer itself, so that needs no device.
    let own = if portal.is_none() && action == "mouse-move" {
        session()?
    } else {
        None
    };
    let (backend, position) = if let Some(Ok(portal)) = &portal {
        portal.dispatch(action, args)?;
        ("portal", None)
    } else if let Some(pointer) = own {
        ("hyprland", Some(pointer.move_to(target(args)?)?))
    } else {
        let mut device = Uinput::open(Path::new("/dev/uinput")).map_err(|e| match &portal {
            Some(Err(why)) => {
                format!("input backend init failed (portal: {why}; uinput unavailable: {e})")
            }
            _ => format!("input backend 'uinput' init failed: {e}"),
        })?;
        ("uinput", device.dispatch(action, args, session)?)
    };
    let mut receipt = vec![
        ("ok".into(), Json::Bool(true)),
        ("action".into(), Json::Str(action.into())),
        ("backend".into(), Json::Str(backend.into())),
    ];
    receipt.extend(position.map(|p| ("pointer_position".into(), Json::Str(p.into()))));
    Ok(Json::Dict(receipt))
}

/// A decimal of at most eight digits, so that it is safe in a compositor command.
fn coordinate(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let good = (1..=8).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    good.then(|| text.parse().ok())?
}

fn target(args: &[String]) -> Outcome<(i64, i64)> {
    let at = |index: usize| args.get(index).and_then(|text| coordinate(text));
    Ok(at(0).zip(at(1)).ok_or("Invalid pointer position")?)
}

/// Whether an active output shows `target`, in the compositor's global layout.
fn on_an_output(outputs: &Json, target: (i64, i64)) -> Outcome<bool> {
    let Json::List(outputs) = outputs else {
        return Err("Invalid Hyprland monitor layout".into());
    };
    let shows = |output: &Json| {
        let int = |key| match output.get(key) {
            Some(Json::Int(number)) => Some(*number),
            _ => None,
        };
        let off = !matches!(
            output.get("disabled"),
            None | Some(Json::Null | Json::Bool(false))
        );
        let mirror = match output.get("mirrorOf") {
            None | Some(Json::Null) => false,
            Some(of) => !matches!(of.as_str(), Some("" | "none")),
        };
        let (x, y, transform) = (int("x")?, int("y")?, int("transform")?);
        let (mut width, mut height) = (int("width")?, int("height")?);
        let scale = match output.get("scale")? {
            Json::Int(number) => *number as f64,
            Json::Float(number) => *number,
            _ => return None,
        };
        let sizes = 1..=100_000;
        if off
            || mirror
            || !(sizes.contains(&width) && sizes.contains(&height))
            || !(0.01..=100.0).contains(&scale)
            || !(0..=7).contains(&transform)
        {
            return None;
        }
        if transform % 2 == 1 {
            std::mem::swap(&mut width, &mut height);
        }
        let within = |at: i64, start: i64, size: i64| {
            start <= at && (at as f64) < start as f64 + size as f64 / scale
        };
        Some(within(target.0, x, width) && within(target.1, y, height))
    };
    Ok(outputs.iter().any(|output| shows(output) == Some(true)))
}

/// The compositor this process was started in, and only that one.
struct HyprPointer {
    hyprctl: PathBuf,
    signature: String,
    socket: PathBuf,
    identity: (u64, u64),
}

impl HyprPointer {
    /// None outside a Hyprland session.
    fn open() -> Outcome<Option<Self>> {
        let Some(signature) = env(HYPRLAND) else {
            return Ok(None);
        };
        let runtime = PathBuf::from(env("XDG_RUNTIME_DIR").unwrap_or_default());
        Self::bind("/usr/bin/hyprctl".into(), signature, &runtime).map(Some)
    }

    fn bind(hyprctl: PathBuf, signature: String, runtime: &Path) -> Outcome<Self> {
        // hyprctl reads an all-digit instance as an index into the running ones.
        let named = signature.bytes().any(|b| !b.is_ascii_digit())
            && signature
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
        if !named || [".", ".."].contains(&signature.as_str()) || !runtime.is_absolute() {
            return Err("Unbound Hyprland session".into());
        }
        let socket = runtime.join("hypr").join(&signature).join(".socket.sock");
        Ok(Self {
            identity: identity(&socket)?,
            hyprctl,
            signature,
            socket,
        })
    }

    fn ctl(&self, args: &[&str]) -> Outcome<String> {
        let unchanged = || -> Outcome<()> {
            if identity(&self.socket)? != self.identity {
                return Err("Hyprland session changed".into());
            }
            Ok(())
        };
        unchanged()?;
        let program = self.hyprctl.to_string_lossy();
        let argv = [&[&program, "--instance", &self.signature], args].concat();
        let done = run(&argv, None, Some(Duration::from_millis(300)))
            .ok()
            .filter(|done| done.code == 0 && !done.timed_out)
            .ok_or("Hyprland pointer command unavailable")?;
        unchanged()?;
        Ok(String::from_utf8_lossy(&done.stdout).trim().to_owned())
    }

    fn position(&self) -> Outcome<(i64, i64)> {
        let text = self.ctl(&["cursorpos"])?;
        let found = text
            .split_once(',')
            .and_then(|(x, y)| coordinate(x).zip(coordinate(y.trim_start())));
        Ok(found.ok_or("Hyprland cursor read-back unavailable")?)
    }

    /// Move the pointer and confirm it by reading it back.
    fn move_to(&self, target: (i64, i64)) -> Outcome<&'static str> {
        let outputs = Json::parse(&self.ctl(&["-j", "monitors"])?)
            .map_err(|_| "Invalid Hyprland monitor layout")?;
        if !on_an_output(&outputs, target)? {
            return Err("Pointer position outside the active Hyprland outputs".into());
        }
        if self.position()? == target {
            return Ok("already_positioned");
        }
        let (x, y) = target;
        let command = format!("hl.dispatch(hl.dsp.cursor.move({{x = {x}, y = {y}}}))");
        if self.ctl(&["eval", &command])? != "ok" {
            return Err("Hyprland refused pointer positioning".into());
        }
        let deadline = Instant::now() + Duration::from_millis(200);
        while self.position()? != target {
            if Instant::now() >= deadline {
                return Err("Requested Hyprland pointer position not observed".into());
            }
            sleep(Duration::from_millis(20));
        }
        Ok("position_observed")
    }
}

/// The device and inode of our own socket at exactly this path, with no symbolic link on the way.
fn identity(socket: &Path) -> Outcome<(u64, u64)> {
    let ours = |meta: &std::fs::Metadata| {
        // SAFETY: getuid only returns a number.
        let uid = unsafe { libc::getuid() };
        meta.file_type().is_socket()
            && meta.uid() == uid
            && socket.canonicalize().is_ok_and(|real| real == socket)
    };
    let meta = socket.symlink_metadata().ok().filter(ours);
    let meta = meta.ok_or("Unverified Hyprland session socket")?;
    Ok((meta.dev(), meta.ino()))
}

// Numbers from linux/uinput.h and linux/input-event-codes.h.
const U: u32 = b'U' as u32;
const UI_DEV_CREATE: libc::Ioctl = libc::_IO(U, 1);
const UI_DEV_SETUP: libc::Ioctl = libc::_IOW::<libc::uinput_setup>(U, 3);
const UI_ABS_SETUP: libc::Ioctl = libc::_IOW::<libc::uinput_abs_setup>(U, 4);
const UI_GET_SYSNAME: libc::Ioctl = libc::_IOR::<[u8; 64]>(U, 44);
const UI_SET_EVBIT: libc::Ioctl = libc::_IOW::<libc::c_int>(U, 100);
const UI_SET_KEYBIT: libc::Ioctl = libc::_IOW::<libc::c_int>(U, 101);
const UI_SET_ABSBIT: libc::Ioctl = libc::_IOW::<libc::c_int>(U, 103);
const BUS_USB: u16 = 3;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const SYN: Event = (EV_SYN, 0, 0);
const KEY_ESC: u16 = 1;
const KEY_MICMUTE: u16 = 248;
const KEY_LEFTSHIFT: u16 = 42;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

/// Type, code and value.
type Event = (u16, u16, i32);

/// A virtual keyboard and absolute pointer the size of the screen. The kernel removes it on close.
struct Uinput {
    // Closed first: that waits long enough for the compositor to read the last events, which the
    // removal of the device would discard.
    _node: Option<File>,
    device: File,
}

impl Uinput {
    fn open(path: &Path) -> Outcome<Self> {
        let device = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|e| format!("cannot open {} for writing: {e}", path.display()))?;
        control(&device, UI_SET_EVBIT, EV_KEY.into())?;
        for key in (KEY_ESC..KEY_MICMUTE).chain([BTN_LEFT, BTN_RIGHT, BTN_MIDDLE]) {
            control(&device, UI_SET_KEYBIT, key.into())?;
        }
        control(&device, UI_SET_EVBIT, EV_ABS.into())?;
        let (width, height) = screen_size();
        for (code, maximum) in [(ABS_X, width), (ABS_Y, height)] {
            control(&device, UI_SET_ABSBIT, code.into())?;
            // SAFETY: the struct is plain integers.
            let mut axis: libc::uinput_abs_setup = unsafe { std::mem::zeroed() };
            axis.code = code;
            axis.absinfo.maximum = maximum.try_into()?;
            control(&device, UI_ABS_SETUP, &raw const axis as usize)?;
        }
        // SAFETY: the struct is plain integers.
        let mut setup: libc::uinput_setup = unsafe { std::mem::zeroed() };
        setup.id = libc::input_id {
            bustype: BUS_USB,
            vendor: 1,
            product: 1,
            version: 1,
        };
        for (to, from) in setup.name.iter_mut().zip(PROG.bytes()) {
            *to = from as libc::c_char;
        }
        control(&device, UI_DEV_SETUP, &raw const setup as usize)?;
        control(&device, UI_DEV_CREATE, 0)?;
        Ok(Self {
            _node: event_node(&device),
            device,
        })
    }

    fn emit(&mut self, events: &[Event]) -> std::io::Result<()> {
        for (kind, code, value) in events {
            // struct input_event; the kernel fills in the time.
            let mut bytes = vec![0; 2 * size_of::<libc::c_ulong>()];
            bytes.extend(kind.to_ne_bytes());
            bytes.extend(code.to_ne_bytes());
            bytes.extend(value.to_ne_bytes());
            self.device.write_all(&bytes)?;
        }
        Ok(())
    }

    fn tap(&mut self, (key, modifiers): &(u16, Vec<u16>)) -> std::io::Result<()> {
        let held = |value| modifiers.iter().map(move |code| (EV_KEY, *code, value));
        let mut events: Vec<Event> = held(1).collect();
        events.extend([SYN, (EV_KEY, *key, 1), SYN, (EV_KEY, *key, 0)]);
        events.extend(held(0).rev());
        events.push(SYN);
        self.emit(&events)
    }

    /// Perform an action; how the pointer position was confirmed, where it can be. `session` opens
    /// the compositor that moves the pointer, if one runs.
    fn dispatch(
        &mut self,
        action: &str,
        args: &[String],
        session: impl FnOnce() -> Outcome<Option<HyprPointer>>,
    ) -> Outcome<Option<&'static str>> {
        match action {
            "mouse-move" | "click" | "double-click" => {
                if args.len() < 2 {
                    return Err("Pointer action requires x and y".into());
                }
                let position = if let Some(pointer) = session()? {
                    Some(pointer.move_to(target(args)?)?)
                } else {
                    let (x, y) = target(args)?;
                    let (x, y) = (x.try_into()?, y.try_into()?);
                    self.emit(&[(EV_ABS, ABS_X, x), (EV_ABS, ABS_Y, y), SYN])?;
                    None
                };
                let (clicks, button) = match (action, args.get(2).map(String::as_str)) {
                    ("mouse-move", _) => (0, BTN_LEFT),
                    ("double-click", _) => (2, BTN_LEFT),
                    (_, Some("right")) => (1, BTN_RIGHT),
                    (_, Some("middle")) => (1, BTN_MIDDLE),
                    _ => (1, BTN_LEFT),
                };
                for _ in 0..clicks {
                    self.emit(&[(EV_KEY, button, 1), SYN, (EV_KEY, button, 0), SYN])?;
                }
                return Ok(position);
            }
            "type" => {
                for key in args.join(" ").chars().filter_map(key_of_char) {
                    self.tap(&key)?;
                    // The kernel drops events when the compositor's small queue is full.
                    sleep(Duration::from_millis(1));
                }
            }
            "key" => self.tap(&key_of_name(args.first().ok_or("key: missing argument")?)?)?,
            "key-combo" => self.tap(&key_of_combo(&args.join(" "))?)?,
            _ => return Err(format!("uinput: unsupported action {action}").into()),
        }
        Ok(None)
    }
}

fn control(device: &File, request: libc::Ioctl, argument: usize) -> std::io::Result<()> {
    // SAFETY: the argument is a number, or points to a live value of the type `request` encodes.
    match unsafe { libc::ioctl(device.as_raw_fd(), request, argument) } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// Open the new device's event node, waiting up to two seconds for udev to set it up: events sent
/// before the compositor has the device are lost. None when this user may not read it.
fn event_node(device: &File) -> Option<File> {
    let mut name = [0u8; 64];
    control(device, UI_GET_SYSNAME, &raw mut name as usize).ok()?;
    let name = CStr::from_bytes_until_nul(&name).ok()?.to_str().ok()?;
    let entries = std::fs::read_dir(Path::new("/sys/devices/virtual/input").join(name)).ok()?;
    let mut names = entries.flatten().map(|entry| entry.file_name());
    let node = names.find(|name| name.as_encoded_bytes().starts_with(b"event"))?;
    let node = Path::new("/dev/input").join(node);
    (0..20).find_map(|_| {
        let opened = File::open(&node).ok();
        if opened.is_none() {
            sleep(Duration::from_millis(100));
        }
        opened
    })
}

/// The key that types `c` on a US layout, with the modifiers it needs.
fn key_of_char(c: char) -> Option<(u16, Vec<u16>)> {
    // Each row: the code of its first key, then the plain and the shifted characters.
    const ROWS: [(u16, &str, &str); 7] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
        (57, " ", ""),
        (15, "\t", ""),
        (28, "\n", ""),
    ];
    ROWS.iter().find_map(|(first, plain, shifted)| {
        let key = |row: &str| row.find(c).map(|at| first + at as u16);
        key(plain)
            .map(|code| (code, vec![]))
            .or_else(|| key(shifted).map(|code| (code, vec![KEY_LEFTSHIFT])))
    })
}

fn key_of_name(name: &str) -> Outcome<(u16, Vec<u16>)> {
    let lower = name.trim().to_lowercase();
    let code = match lower.as_str() {
        "enter" | "return" => 28,
        "tab" => 15,
        "escape" | "esc" => KEY_ESC,
        "backspace" => 14,
        "delete" | "del" => 111,
        "space" => 57,
        "up" => 103,
        "down" => 108,
        "left" => 105,
        "right" => 106,
        "home" => 102,
        "end" => 107,
        "pageup" => 104,
        "pagedown" => 109,
        "insert" => 110,
        _ => {
            let mut chars = name.trim().chars();
            if let (Some(only), None) = (chars.next(), chars.next()) {
                if let Some(key) = key_of_char(only) {
                    return Ok(key);
                }
            }
            let digits = |n: &&str| n.bytes().all(|b| b.is_ascii_digit());
            let number = lower.strip_prefix('f').filter(digits);
            match number.and_then(|n| n.parse::<u16>().ok()) {
                Some(n @ 1..=10) => 58 + n,
                Some(n @ 11..=12) => 76 + n,
                _ => return Err(format!("unknown key name: {name}").into()),
            }
        }
    };
    Ok((code, vec![]))
}

/// A combination such as `ctrl+shift+F5`. Unknown modifiers are ignored.
fn key_of_combo(combo: &str) -> Outcome<(u16, Vec<u16>)> {
    let parts: Vec<_> = combo
        .split(['-', '+'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let (last, modifiers) = parts.split_last().ok_or("no key named")?;
    let modifier = |part: &&str| match part.to_lowercase().as_str() {
        "ctrl" | "control" => Some(29),
        "alt" => Some(56),
        "shift" => Some(KEY_LEFTSHIFT),
        "super" | "win" | "meta" => Some(125),
        _ => None,
    };
    let (key, extra) = key_of_name(last)?;
    let held = modifiers.iter().filter_map(modifier).chain(extra).collect();
    Ok((key, held))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Seek},
        os::unix::{fs::PermissionsExt, net::UnixListener},
    };

    fn owned(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    /// The events an action writes, as type:code:value.
    fn events(action: &str, args: &[&str]) -> Result<String, String> {
        session_events(action, args, None).0
    }

    /// What an action in a compositor's session gave, then the events it wrote either way.
    fn session_events(
        action: &str,
        args: &[&str],
        session: Option<HyprPointer>,
    ) -> (Result<String, String>, String) {
        let mut file = tempfile::tempfile().unwrap();
        let mut device = Uinput {
            _node: None,
            device: file.try_clone().unwrap(),
        };
        let done = device.dispatch(action, &owned(args), || Ok(session));
        let mut bytes = Vec::new();
        file.rewind().unwrap();
        file.read_to_end(&mut bytes).unwrap();
        let (rows, []) = bytes.as_chunks::<{ size_of::<libc::input_event>() }>() else {
            panic!("a part of an event");
        };
        let show = |row: &[u8; size_of::<libc::input_event>()]| {
            let half = |at: usize| u16::from_ne_bytes([row[at], row[at + 1]]);
            let at = row.len() - 8;
            let value = i32::from_ne_bytes(row[at + 4..].try_into().unwrap());
            format!("{}:{}:{value}", half(at), half(at + 2))
        };
        let written = rows.iter().map(show).collect::<Vec<_>>().join(" ");
        (
            done.map(|_| written.clone()).map_err(|e| e.to_string()),
            written,
        )
    }

    #[test]
    fn events_match_the_python_ones() {
        for (action, args, wanted) in [
            ("mouse-move", &["-5", "20"][..], "3:0:-5 3:1:20 0:0:0"),
            (
                "click",
                &["1", "2", "right"],
                "3:0:1 3:1:2 0:0:0 1:273:1 0:0:0 1:273:0 0:0:0",
            ),
            (
                "double-click",
                &["3", "4", "middle"],
                "3:0:3 3:1:4 0:0:0 1:272:1 0:0:0 1:272:0 0:0:0 1:272:1 0:0:0 1:272:0 0:0:0",
            ),
            (
                "type",
                &["a", ">é"],
                "0:0:0 1:30:1 0:0:0 1:30:0 0:0:0 0:0:0 1:57:1 0:0:0 1:57:0 0:0:0 \
                 1:42:1 0:0:0 1:52:1 0:0:0 1:52:0 1:42:0 0:0:0",
            ),
            ("key", &[" F11 "], "0:0:0 1:87:1 0:0:0 1:87:0 0:0:0"),
            (
                "key-combo",
                &["Ctrl+Bogus+Shift-A"],
                "1:29:1 1:42:1 1:42:1 0:0:0 1:30:1 0:0:0 1:30:0 1:42:0 1:42:0 1:29:0 0:0:0",
            ),
        ] {
            assert_eq!(events(action, args).as_deref(), Ok(wanted), "{action}");
        }
        for (action, args, wanted) in [
            ("click", &["1"][..], "Pointer action requires x and y"),
            ("click", &["1.5", "2"], "Invalid pointer position"),
            (
                "mouse-move",
                &["123456789", "2"],
                "Invalid pointer position",
            ),
            ("key", &["f13"], "unknown key name: f13"),
            ("key", &["f+1"], "unknown key name: f+1"),
            ("key", &[], "key: missing argument"),
            ("key-combo", &["+-"], "no key named"),
            ("scroll", &[], "uinput: unsupported action scroll"),
        ] {
            assert_eq!(events(action, args), Err(wanted.into()), "{action}");
        }
    }

    #[test]
    fn keys_match_the_python_maps() {
        let codes = |text: &str| -> Vec<(u16, bool)> {
            let keys = text.chars().map(|c| key_of_char(c).unwrap());
            keys.map(|(code, held)| (code, held == [KEY_LEFTSHIFT]))
                .collect()
        };
        let plain = "\t\n '0123456789=;[]\\`-,./abcdefghijklmnopqrstuvwxyz";
        let wanted = [
            15, 28, 57, 40, 11, 2, 3, 4, 5, 6, 7, 8, 9, 10, 13, 39, 26, 27, 43, 41, 12, 51, 52, 53,
            30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47,
            17, 45, 21, 44,
        ];
        assert_eq!(codes(plain), wanted.map(|code| (code, false)));
        let shifted = "\"#$%&()*+:<>?@AZ^_{|}~!";
        let wanted = [
            40, 4, 5, 6, 8, 10, 11, 9, 13, 39, 51, 52, 53, 3, 30, 44, 7, 12, 26, 43, 27, 41, 2,
        ];
        assert_eq!(codes(shifted), wanted.map(|code| (code, true)));
        assert_eq!(key_of_char('é'), None);
        let names = "enter return tab escape esc backspace delete del space up down left right \
                     home end pageup pagedown insert f1 f2 f3 f4 f5 f6 f7 f8 f9 f10 f11 f12";
        let found: Vec<_> = names
            .split_whitespace()
            .map(|name| key_of_name(name).unwrap().0)
            .collect();
        let wanted = [
            28, 28, 15, 1, 1, 14, 111, 111, 57, 103, 108, 105, 106, 102, 107, 104, 109, 110, 59,
            60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88,
        ];
        assert_eq!(found, wanted);
    }

    #[test]
    fn a_node_that_is_not_uinput_is_refused() {
        assert!(Uinput::open(Path::new("/dev/null")).is_err());
        assert!(Uinput::open(Path::new("/nonexistent/uinput")).is_err());
    }

    #[test]
    fn outputs_are_checked_in_the_global_layout() {
        let on = |outputs: &str, target| on_an_output(&Json::parse(outputs).unwrap(), target);
        let turned = r#"[{"x":-864,"y":60,"width":1920,"height":1080,"scale":1.25,"transform":1}]"#;
        assert!(on(turned, (-864, 60)).unwrap());
        assert!(on(turned, (-1, 1595)).unwrap());
        assert!(!on(turned, (-1, 1596)).unwrap());
        assert!(!on(turned, (0, 100)).unwrap());
        let moved = r#"{"x":20,"y":0,"width":3840,"height":2160,"scale":2.5,"transform":0}"#;
        for (target, shown) in [((10, 100), false), ((20, 0), true), ((1555, 863), true)] {
            let both = turned.replace("}]", &format!("}},{moved}]"));
            assert_eq!(on(&both, target).unwrap(), shown, "{target:?}");
        }
        assert!(!on(&format!("[{moved}]"), (1556, 400)).unwrap());
        for change in [r#""disabled":true"#, r#""mirrorOf":"DP-1""#, r#""scale":0"#] {
            // The last value of a repeated key counts.
            let changed = turned.replace("}]", &format!(",{change}}}]"));
            assert!(!on(&changed, (-864, 60)).unwrap(), "{change}");
        }
        assert!(on("{}", (0, 0)).is_err());
    }

    /// A session with a hyprctl that logs its calls, each with its number of arguments, and moves its cursor by `eval`.
    fn session(eval: &str) -> (tempfile::TempDir, UnixListener, HyprPointer) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("hypr/own_1")).unwrap();
        let socket = UnixListener::bind(root.join("hypr/own_1/.socket.sock")).unwrap();
        let program = root.join("hyprctl");
        let script = format!(
            r#"#!/bin/sh
cd {} || exit 1
echo "$# $*" >> log
case $3 in
-j) echo '[{{"x":0,"y":0,"width":100,"height":100,"scale":1.0,"transform":0}}]' ;;
cursorpos) cat at 2>/dev/null || echo '1, 2' ;;
eval) {eval} ;;
esac
"#,
            root.display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pointer = HyprPointer::bind(program, "own_1".into(), &root).unwrap();
        (dir, socket, pointer)
    }

    #[test]
    fn hyprland_moves_are_read_back() {
        let (dir, _socket, pointer) = session("echo '7, 8' > at; echo ok");
        let log = || std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(pointer.move_to((1, 2)).unwrap(), "already_positioned");
        assert!(!log().contains("eval"));
        assert_eq!(pointer.move_to((7, 8)).unwrap(), "position_observed");
        assert!(log().contains(
            "4 --instance own_1 eval hl.dispatch(hl.dsp.cursor.move({x = 7, y = 8}))\n\
             3 --instance own_1 cursorpos\n"
        ));
        let refusal = |pointer: &HyprPointer, target| {
            let refused = pointer.move_to(target).unwrap_err();
            refused.to_string()
        };
        assert_eq!(
            refusal(&pointer, (100, 0)),
            "Pointer position outside the active Hyprland outputs"
        );
        for (eval, wanted) in [
            ("echo no", "Hyprland refused pointer positioning"),
            (
                "echo ok",
                "Requested Hyprland pointer position not observed",
            ),
            ("exit 3", "Hyprland pointer command unavailable"),
            ("exec sleep 5", "Hyprland pointer command unavailable"),
            (
                "echo > n; mv n hypr/own_1/.socket.sock; echo ok",
                "Unverified Hyprland session socket",
            ),
        ] {
            let (_dir, _socket, pointer) = session(eval);
            assert_eq!(refusal(&pointer, (7, 8)), wanted, "{eval}");
        }
    }

    /// The absolute axes are never written: they know nothing of the compositor's layout.
    #[test]
    fn a_click_follows_a_confirmed_move_and_nothing_else() {
        let click = "1:272:1 0:0:0 1:272:0 0:0:0";
        let ask = "--instance own_1 -j monitors\n";
        let read = "--instance own_1 cursorpos\n";
        let outside = "Pointer position outside the active Hyprland outputs";
        let unseen = "Requested Hyprland pointer position not observed";
        for (action, args, eval, wanted, calls) in [
            ("mouse-move", ["1", "2"], "", Ok(""), 2),
            ("click", ["1", "2"], "", Ok(click), 2),
            (
                "click",
                ["7", "8"],
                "echo '7, 8' > at; echo ok",
                Ok(click),
                4,
            ),
            ("click", ["100", "40"], "", Err(outside), 1),
            (
                "click",
                ["1+1", "40"],
                "",
                Err("Invalid pointer position"),
                0,
            ),
            ("double-click", ["7", "8"], "echo ok", Err(unseen), 4),
        ] {
            let (dir, _socket, pointer) = session(eval);
            let (done, written) = session_events(action, &args, Some(pointer));
            let wanted = wanted.map(str::to_owned).map_err(str::to_owned);
            assert_eq!(done, wanted, "{action} {args:?}");
            assert_eq!(written, wanted.unwrap_or_default(), "{action} {args:?}");
            let log = std::fs::read_to_string(dir.path().join("log")).unwrap_or_default();
            assert_eq!(log.matches("eval").count(), usize::from(calls == 4));
            assert_eq!(log.contains(ask), calls > 0);
            assert_eq!(log.contains(read), calls > 1);
            assert!(calls == 4 || log.lines().count() == calls, "{log}");
        }

        let (dir, _socket, pointer) = session("echo ok");
        std::fs::write(dir.path().join("at"), "invalid").unwrap();
        let (done, written) = session_events("click", &["7", "8"], Some(pointer));
        assert_eq!(done.unwrap_err(), "Hyprland cursor read-back unavailable");
        assert_eq!(written, "");
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert!(!log.contains("eval"));

        // A move alone needs no virtual device: the receipt names the compositor.
        let (_dir, _socket, pointer) = session("echo '7, 8' > at; echo ok");
        let pointer = std::cell::Cell::new(Some(pointer));
        let args = owned(&["7", "8"]);
        let receipt = perform("mouse-move", &args, "uinput", || Ok(pointer.take())).unwrap();
        assert_eq!(
            receipt.dumps(false, true),
            r#"{"ok": true, "action": "mouse-move", "backend": "hyprland", "pointer_position": "position_observed"}"#
        );

        // A session that was replaced is not even asked.
        let (dir, _socket, mut pointer) = session("echo ok");
        pointer.identity.1 += 1;
        let (done, written) = session_events("click", &["7", "8"], Some(pointer));
        assert_eq!(done.unwrap_err(), "Hyprland session changed");
        assert_eq!(written, "");
        assert!(!dir.path().join("log").exists());
    }

    #[test]
    fn only_a_verified_hyprland_session_is_used() {
        let (_dir, _socket, pointer) = session("echo ok");
        let root = pointer.socket.ancestors().nth(3).unwrap();
        let bind = |name: &str, runtime: &Path| {
            HyprPointer::bind("hyprctl".into(), name.into(), runtime).is_ok()
        };
        assert!(bind("own_1", root));
        std::os::unix::fs::symlink("own_1", root.join("hypr/link")).unwrap();
        std::fs::create_dir(root.join("hypr/7")).unwrap();
        let _numbered = UnixListener::bind(root.join("hypr/7/.socket.sock")).unwrap();
        for name in ["", "7", "..", "a/b", "link", "absent"] {
            assert!(!bind(name, root), "{name}");
        }
        assert!(!bind("own_1", Path::new("relative")));
    }
}
