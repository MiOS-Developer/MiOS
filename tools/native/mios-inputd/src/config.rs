// AI-hint: Layered global input SSOT schema and canonical chord normalization.
// AI-related: usr/share/mios/mios.toml [keybindings.global], tools/native/mios-resolver, src/mios-rs/mios-gate/src/keybinds.rs (IDENTITY_SOURCES mirrors IdentitySource; FF_MAX_EFFECTS mirrors the clone_ff_effects_max bound)
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const CONTEXTS: [&str; 9] = [
    "desktop-2d",
    "desktop-3d",
    "terminal",
    "vm-passthrough",
    "game",
    "controller",
    "app-capture",
    // I3 (C-16): no compositor, or this user's active seat session is a tty. Not a window class.
    "console",
    "shell",
];
pub const VIRTUAL_PREFIX: &str = "mios-vctl";

pub use crate::sessions::SessionRoute;

pub use mios_resolver::keybindings::{axis_code, button_code, normalize_chord, system_layer_code};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Binding {
    pub id: String,
    pub tier: u8,
    pub chord: String,
    pub action: String,
    #[serde(default)]
    pub bypass: Option<String>,
    #[serde(default)]
    pub contexts: Vec<String>,
    #[serde(default)]
    pub passthrough: Vec<String>,
    #[serde(default = "host_scope")]
    pub scope: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub always_active: bool,
}
fn host_scope() -> String {
    "host".into()
}
impl Binding {
    /// R-09: a row without `contexts` is active in every context except `console` (no compositor runs there).
    pub fn active_in(&self, context: &str) -> bool {
        self.scope == "host"
            && ((self.always_active && context != "console")
                || (((self.contexts.is_empty() && context != "console")
                    || self.contexts.iter().any(|c| c == context))
                    && !self.passthrough.iter().any(|c| c == context)))
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ControllerConfig {
    pub enabled: bool,
    pub exclusive_grab: bool,
    pub guide_button: String,
    #[serde(default)]
    pub guide_double_press_ms: u64,
    #[serde(default)]
    pub guide_double_press_action: String,
    /// Guide held alone for capture_hold_ms, then released (Kabu, 2026-12-22: 3D mode). Absent, empty or "none": off.
    #[serde(default)]
    pub guide_hold_action: String,
    pub mode_override_chord: Vec<String>,
    /// The legacy thumbstick chord controls focused-window ownership in every
    /// backend. Absent keeps the earlier room-toggle/held-release contract.
    #[serde(default)]
    pub global_capture_toggle: bool,
    /// A reserved per-controller focused-window zoom chord. Its singles wait
    /// for release so neither a menu nor an app button leaks into the chord.
    #[serde(default)]
    pub window_zoom_chord: Vec<String>,
    pub pointer_hz: u32,
    pub stick_deadzone: f64,
    /// Legacy pixels per poll, read only when the per-second policy is absent.
    pub pointer_max_speed_px: f64,
    #[serde(default)]
    pub pointer_max_speed_px_s: Option<f64>,
    #[serde(default)]
    pub pointer_response_exponent: Option<f64>,
    #[serde(default)]
    pub pointer_smoothing_ms: f64,
    pub scroll_sensitivity: f64,
    #[serde(default)]
    pub system_layer: BTreeMap<String, String>,
    pub cursor_mode_button: String,
    pub cursor_mode_contexts: Vec<String>,
    /// Optional named compositor cursor for 2D controller pointer motion.
    /// Empty preserves the application's normal cursor.
    #[serde(default)]
    pub cursor_shape: String,
    /// Exact evdev name of the controller's uinput pointer, shared with the
    /// compositor's device-aware cursor lease. Empty retains legacy policy.
    #[serde(default)]
    pub virtual_pointer: String,
    pub legacy_pad_state_path: std::path::PathBuf,
    pub debounce_ms: u64,
    pub scan_ms: u64,
    pub captured_system_layer: bool,
    pub capture_fullscreen: bool,
    /// Captured window contexts that retain their configured navigation profile
    /// instead of forwarding an uninterpreted virtual gamepad to the window.
    #[serde(default)]
    pub capture_navigation_contexts: Vec<String>,
    pub capture_tag: String,
    /// Set by a held toggle_chord release; cancels fullscreen==2, capture_tag and the room input_owner for that
    /// window (every window kind alike) until the next North capture removes it.
    pub release_tag: String,
    /// Marks a fullscreen the bridge itself set (North hold); a release unsets only that fullscreen.
    pub capture_fullscreen_tag: String,
    /// Retired (I1): serve never execs a fallback owner. Present only so a planted key is rejected, not ignored.
    #[serde(default, skip_serializing)]
    pub recovery_argv: Option<toml::Value>,
    pub context_poll_ms: u64,
    pub context_stale_ms: u64,
    #[serde(default = "capture_hold_ms")]
    pub capture_hold_ms: u64,
    /// C-32: notify on every capture and release ("Controller -> <app>. Hold L3+R3 to release.").
    #[serde(default)]
    pub capture_osd: bool,
    /// The notifier argv; one argument carries `{message}`. Runs off the forwarding loop after the compositor
    /// confirmed the ownership transaction.
    #[serde(default)]
    pub capture_osd_argv: Vec<String>,
    /// The raw [keybindings.global.controller.nav] table (serialized so a policy edit reloads every router).
    #[serde(default, rename = "nav")]
    pub nav_table: Option<toml::Value>,
    /// The resolved nav projection (step I2): profiles with `inherits` applied.
    #[serde(skip)]
    pub nav: crate::nav::NavConfig,
    /// `[keybindings.global.controller.room]` (spec P1, C-14b): the room's additions to the Hypr3D map. A value is an
    /// action fired on press (on the toggle_chord buttons and Guide: on a clean release/tap) or `[tap, hold]`
    /// (tap on release before capture_hold_ms, hold once at it). `"none"` unbinds.
    #[serde(default)]
    pub room: BTreeMap<String, RoomAction>,
    /// I3: the Linux console (VT) side: the pty bridge's pointer source (gpm or evdev) for tmux-os mouse reports.
    #[serde(default)]
    pub console: ConsoleConfig,
    /// I4 (O-7): `[keybindings.global.controller.quirks.<name>]` per-driver code fixups. MiOS maps by evdev codes; a
    /// quirk names a kernel driver (sysfs) or USB ids and remaps the codes that driver reports into the positional
    /// Linux gamepad layout (BTN_NORTH = top face button, BTN_DPAD_* = the d-pad).
    #[serde(default)]
    pub quirks: BTreeMap<String, Quirk>,
    /// I4: the agent virtual controller (`mios-inputd vpad`): a per-session uinput pad driven with eased analog curves.
    #[serde(default)]
    pub agent_pad: AgentPadConfig,
    /// [keybindings.global.controller.teleport]: what names a controller across replug and drivers, and whether the
    /// input teleport is on.
    #[serde(default)]
    pub teleport: TeleportConfig,
    /// The most force-feedback effects a virtual pad clone offers a game; the physical pad's own effect slots
    /// (EVIOCGEFFECTS) cap it and 0 turns rumble passthrough off (the clone then has no EV_FF at all).
    #[serde(default = "clone_ff_effects_max")]
    pub clone_ff_effects_max: u32,
    /// Controllers assigned to explicit local or remote terminal panes.
    #[serde(default)]
    pub sessions: Vec<SessionRoute>,
    /// [keybindings.global.controller.osk]: while the glass keyboard is shown over a focused text field, the listed
    /// buttons (the HAT folds into BTN_DPAD_*) drive the keyboard instead of the desktop.
    #[serde(default)]
    pub osk: OskConfig,
    /// [keybindings.global.controller.touchpad]: the controller's own touchpad while Guide is held (touchpad.rs).
    #[serde(default)]
    pub touchpad: TouchpadConfig,
}
/// [keybindings.global.controller.touchpad]. The desktop reads a controller's touchpad like any touchpad and the
/// bridge never grabs it, except while Guide is held: then it replays it on `mios-vctl-touchpad-<eventN>` with
/// `extra_fingers` more fingers, so a 2-touch pad fires the 3- and 4-finger gestures. Lenient on purpose (no
/// deny_unknown_fields): a key added later must not make an older binary refuse the whole configuration.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct TouchpadConfig {
    pub guide_mirror: bool,
    /// Fingers added to the real ones while Guide is held (1..=3; the virtual touchpad has 5 slots).
    pub extra_fingers: usize,
    /// How far apart the added fingers sit, in millimetres.
    pub finger_spacing_mm: u32,
    /// The touchpad's width when its driver reports no resolution (hid-playstation), in millimetres.
    pub width_mm: u32,
}
impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            guide_mirror: false,
            extra_fingers: 2,
            finger_spacing_mm: 10,
            width_mm: 52,
        }
    }
}
impl TouchpadConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=3).contains(&self.extra_fingers) {
            return Err("controller.touchpad.extra_fingers must be 1..=3".into());
        }
        if !(4..=30).contains(&self.finger_spacing_mm) {
            return Err("controller.touchpad.finger_spacing_mm must be 4..=30".into());
        }
        if !(20..=200).contains(&self.width_mm) {
            return Err("controller.touchpad.width_mm must be 20..=200".into());
        }
        Ok(())
    }
}
/// [keybindings.global.controller.osk]. `mios-inputd osk serve` (the glass keyboard's input-method link) answers on
/// `socket` whether a button press belongs to the keyboard right now; no answer within `request_timeout_ms` (or no
/// keyboard) leaves the button to the desktop.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct OskConfig {
    pub enabled: bool,
    /// Relative to $XDG_RUNTIME_DIR.
    pub socket: String,
    pub request_timeout_ms: u64,
    /// Button name -> keyboard control (crate::osk::Control names).
    pub controls: BTreeMap<String, String>,
    /// `vvvv:pppp` USB ids whose keyboard interfaces never count as a typing keyboard on this seat (a KVM's emulated
    /// keyboard: whoever types through it types on their own keyboard elsewhere). Read from
    /// [desktop.dock.osk].ignore_keyboards, not from this strict table, so an older binary given a newer mios.toml
    /// still loads its policy.
    #[serde(skip)]
    pub ignore_keyboards: Vec<String>,
}
impl Default for OskConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            socket: "mios/osk.sock".into(),
            request_timeout_ms: 40,
            controls: BTreeMap::new(),
            ignore_keyboards: Vec::new(),
        }
    }
}
pub const OSK_CONTROLS: [&str; 8] = [
    "up",
    "down",
    "left",
    "right",
    "activate",
    "backspace",
    "space",
    "close",
];
impl OskConfig {
    pub fn validate(&self) -> Result<(), String> {
        let rel = std::path::Path::new(&self.socket);
        if self.socket.is_empty()
            || rel.is_absolute()
            || rel
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("controller.osk.socket: a relative path under $XDG_RUNTIME_DIR".into());
        }
        if !(1..=500).contains(&self.request_timeout_ms) {
            return Err("controller.osk.request_timeout_ms must be 1..=500".into());
        }
        for id in &self.ignore_keyboards {
            if crate::osk::usb_id(id).is_none() {
                return Err(format!(
                    "desktop.dock.osk.ignore_keyboards: {id:?} is not a vvvv:pppp USB id"
                ));
            }
        }
        for (button, control) in &self.controls {
            if crate::nav::button_code(button).is_none() {
                return Err(format!("controller.osk.controls: unknown button {button}"));
            }
            if !OSK_CONTROLS.contains(&control.as_str()) {
                return Err(format!(
                    "controller.osk.controls.{button}: one of {}",
                    OSK_CONTROLS.join(", ")
                ));
            }
        }
        Ok(())
    }
}
/// One per-driver quirk (O-7). `drivers` are kernel driver names (`/sys/class/input/eventN/device/device/driver`),
/// `ids` are `vvvv:pppp` USB ids (hex); either matches. `remap` maps a reported code to the positional code: keys are
/// button names or hex codes ("0x2c0" = BTN_TRIGGER_HAPPY1), values are button names. The map must be one-to-one so
/// the captured app still receives the driver's own codes (the virtual pad is a clone of the device).
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Quirk {
    /// A higher tier turns a vendor quirk off with `enabled = false` (tables merge per key, so an empty remap could not).
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub drivers: Vec<String>,
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default)]
    pub remap: BTreeMap<String, String>,
    #[serde(default)]
    pub note: String,
}
fn yes() -> bool {
    true
}
/// BTN_SOUTH..BTN_THUMBR: the codes every gamepad reports itself.
pub const GAMEPAD_BLOCK: std::ops::RangeInclusive<u16> = 0x130..=0x13e;
/// The merged remap of one device is usable only if it keeps the device's buttons distinct: no two codes the device
/// reports may route as the same positional code (else one button would shadow another, and the inverse map that
/// gives a captured app the driver's own codes back would be ambiguous). A source the device never reports is inert.
/// Returns the first collision as (first code, second code, shared positional code).
pub fn quirk_collision(device_keys: &[u16], map: &BTreeMap<u16, u16>) -> Option<(u16, u16, u16)> {
    let mut seen: BTreeMap<u16, u16> = BTreeMap::new();
    for k in device_keys.iter().copied().collect::<BTreeSet<_>>() {
        let to = map.get(&k).copied().unwrap_or(k);
        if let Some(prev) = seen.insert(to, k) {
            return Some((prev, k, to));
        }
    }
    None
}
/// A remap key: a button name or a hex evdev key code (0x100..=0x2ff).
pub fn quirk_code(name: &str) -> Result<u16, String> {
    if let Some(hex) = name.strip_prefix("0x") {
        let c = u16::from_str_radix(hex, 16)
            .map_err(|_| format!("quirk code {name}: hex evdev key code"))?;
        return if (0x100..=0x2ff).contains(&c) {
            Ok(c)
        } else {
            Err(format!(
                "quirk code {name}: outside the evdev button range 0x100..0x2ff"
            ))
        };
    }
    button_code(name).map_err(|e| format!("quirk code {name}: {e}"))
}
impl Quirk {
    /// The reported -> positional code map.
    pub fn codes(&self) -> Result<BTreeMap<u16, u16>, String> {
        let mut out = BTreeMap::new();
        let mut targets = BTreeSet::new();
        for (from, to) in &self.remap {
            let (f, t) = (quirk_code(from)?, quirk_code(to)?);
            if !targets.insert(t) {
                return Err(format!(
                    "quirk remap: {to} is the target of two codes (the map must be one-to-one)"
                ));
            }
            out.insert(f, t);
        }
        // Every gamepad reports the face/shoulder/stick-click block itself, so a target there must also be a remapped
        // source (a swap within the block): BTN_WEST -> BTN_NORTH alone would route two physical buttons as North.
        // Targets outside the block (xpad's dpad_to_buttons -> BTN_DPAD_*) are checked per device at open.
        for (from, to) in &self.remap {
            let t = quirk_code(to)?;
            if GAMEPAD_BLOCK.contains(&t) && !out.contains_key(&t) {
                return Err(format!("quirk remap: {from} -> {to} leaves {to} itself unmapped, so two buttons would report {to} (remap it too: a swap)"));
            }
        }
        Ok(out)
    }
    pub fn matches(&self, driver: Option<&str>, vendor: u16, product: u16) -> bool {
        let id = format!("{vendor:04x}:{product:04x}");
        self.enabled
            && (driver.is_some_and(|d| self.drivers.iter().any(|x| x == d))
                || self.ids.iter().any(|x| x.eq_ignore_ascii_case(&id)))
    }
}
/// The remap for one device: every matching quirk's map (later names win on a shared code), as (forward, inverse).
pub fn quirk_maps(
    quirks: &BTreeMap<String, Quirk>,
    driver: Option<&str>,
    vendor: u16,
    product: u16,
) -> (Vec<String>, BTreeMap<u16, u16>) {
    let mut names = vec![];
    let mut map = BTreeMap::new();
    for (name, q) in quirks {
        if q.matches(driver, vendor, product) {
            if let Ok(m) = q.codes() {
                names.push(name.clone());
                map.extend(m);
            }
        }
    }
    (names, map)
}
/// [keybindings.global.controller.agent_pad] (I4): the agent virtual controller. A pad is a uinput gamepad held by one
/// `mios-inputd vpad hold` process; every stick/trigger change is an eased ramp sampled at `rate_hz`, never a jump.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentPadConfig {
    pub enabled: bool,
    /// evdev name of an unseated pad (it drives the session it is created in); `{id}` is the pad id. A seat's pad is
    /// named by [desktop.nested.devices].virtual_pad_name, so `mios-gen nested-session --device virtual-pad` binds it.
    pub name: String,
    /// `vvvv:pppp` USB ids the pad reports (BUS_VIRTUAL).
    pub usb_id: String,
    /// Motion sample rate.
    pub rate_hz: u32,
    /// Default curve: linear, in, out or in-out (cubic smoothstep: zero velocity at both ends).
    pub ease: String,
    /// Default ramp length; `min_ms` is the floor every ramp is stretched to, so nothing ever teleports.
    pub ramp_ms: u64,
    pub min_ms: u64,
    pub max_ms: u64,
    /// A button tap's press length.
    pub tap_ms: u64,
    /// The holder exits (destroying the pad) after this long without a command while every axis is at rest.
    pub idle_exit_s: u64,
    /// Under $XDG_RUNTIME_DIR: one control socket and state file per pad.
    pub socket_dir: String,
}
impl Default for AgentPadConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            name: "MiOS Agent Pad {id}".into(),
            usb_id: "1209:4d50".into(),
            rate_hz: 250,
            ease: "in-out".into(),
            ramp_ms: 400,
            min_ms: 80,
            max_ms: 10_000,
            tap_ms: 80,
            idle_exit_s: 900,
            socket_dir: "mios-inputd/vpad".into(),
        }
    }
}
pub const EASES: [&str; 4] = ["linear", "in", "out", "in-out"];
impl AgentPadConfig {
    pub fn usb(&self) -> Result<(u16, u16), String> {
        let (v, p) = self
            .usb_id
            .split_once(':')
            .ok_or("agent_pad.usb_id: vvvv:pppp")?;
        let h = |s: &str| {
            u16::from_str_radix(s, 16).map_err(|_| "agent_pad.usb_id: hex vvvv:pppp".to_string())
        };
        Ok((h(v)?, h(p)?))
    }
    pub fn validate(&self) -> Result<(), String> {
        self.usb()?;
        if !self.name.contains("{id}")
            || self.name.len() > 60
            || self.name.chars().any(char::is_control)
            || self.name.starts_with(VIRTUAL_PREFIX)
        {
            return Err(
                "agent_pad.name: a printable evdev name with {id} (not in the mios-vctl namespace)"
                    .into(),
            );
        }
        if !(10..=1000).contains(&self.rate_hz) || !EASES.contains(&self.ease.as_str()) {
            return Err("agent_pad: rate_hz 10..=1000 and ease linear|in|out|in-out".into());
        }
        if self.min_ms == 0
            || self.min_ms > self.ramp_ms
            || self.ramp_ms > self.max_ms
            || self.max_ms > 60_000
            || !(10..=2000).contains(&self.tap_ms)
        {
            return Err(
                "agent_pad: 0 < min_ms <= ramp_ms <= max_ms <= 60000 and tap_ms 10..=2000".into(),
            );
        }
        if !(10..=86_400).contains(&self.idle_exit_s) {
            return Err("agent_pad.idle_exit_s: 10..=86400".into());
        }
        let p = Path::new(&self.socket_dir);
        if self.socket_dir.is_empty()
            || p.is_absolute()
            || !p
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err(
                "agent_pad.socket_dir: a relative path under XDG_RUNTIME_DIR without '..'".into(),
            );
        }
        Ok(())
    }
}
/// One source of a controller's stable identity, as named in [keybindings.global.controller.teleport]
/// .identity_sources: the serial of the USB device the pad sits under (sysfs), the driver's unique id (EVIOCGUNIQ:
/// a Bluetooth address, the xone serial) or the physical path (EVIOCGPHYS). Only `phys` is weak: it names a port, so
/// the same pad in another port is another controller. The mios-gate keybinds audit mirrors these names
/// (IDENTITY_SOURCES).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum IdentitySource {
    UsbSerial,
    Uniq,
    Phys,
}
impl IdentitySource {
    pub const ALL: [IdentitySource; 3] = [Self::UsbSerial, Self::Uniq, Self::Phys];
    /// The SSOT spelling, also reported as a device's `identity_source`.
    pub fn name(self) -> &'static str {
        match self {
            Self::UsbSerial => "usb_serial",
            Self::Uniq => "uniq",
            Self::Phys => "phys",
        }
    }
    /// A strong source names the pad itself; a weak one only where it is plugged in.
    pub fn strong(self) -> bool {
        self != Self::Phys
    }
}
/// [keybindings.global.controller.teleport]: the input teleport (a controller held at one MiOS machine drives a
/// session on another). P0 ships only what later phases build on inside mios-inputd; there is no network code here.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct TeleportConfig {
    /// Off until the P1 acceptance passes; nothing teleports while false.
    pub enabled: bool,
    /// The order in which a controller's identity sources are tried; the first with a non-blank value names it.
    pub identity_sources: Vec<IdentitySource>,
}
impl Default for TeleportConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            identity_sources: IdentitySource::ALL.to_vec(),
        }
    }
}
impl TeleportConfig {
    pub fn validate(&self) -> Result<(), String> {
        let distinct: BTreeSet<_> = self.identity_sources.iter().collect();
        if self.identity_sources.is_empty() || distinct.len() != self.identity_sources.len() {
            return Err(
                "controller.teleport.identity_sources: one or more distinct sources (usb_serial, uniq, phys)"
                    .into(),
            );
        }
        Ok(())
    }
}
/// The kernel's FF_MAX_EFFECTS: no force-feedback device holds more effects (input_ff_create clamps to it).
pub const FF_MAX_EFFECTS: u32 = 96;
fn clone_ff_effects_max() -> u32 {
    16
}
/// [keybindings.global.controller.console] (I3, C-18). The console bridge wraps a VT tmux client in a pty and turns
/// pointer events into mouse reports (SGR 1006, or the legacy encoding) only while the client has mouse mode on.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct ConsoleConfig {
    /// mios-terminal wraps a local VT tmux client in `mios-inputd console-bridge`.
    pub bridge: bool,
    /// Pointer source: "auto" (gpm when its socket exists, else evdev), "gpm", "evdev" or "off".
    pub mouse: String,
    /// The gpm client socket (the daemon draws the console pointer; MiOS reads its events while mouse mode is on).
    pub gpm_socket: std::path::PathBuf,
    /// evdev source: pointer devices by name, read without a grab (the controller's cursor-mode virtual pointer).
    pub pointer_names: Vec<String>,
    /// evdev source: pointer pixels per character cell (x, y).
    pub cell_px: [u32; 2],
    /// tmux:keymap: the popup argv; `{file}` is the rendered controller map (`mios-inputd map --text`).
    pub keymap_argv: Vec<String>,
}
impl Default for ConsoleConfig {
    fn default() -> Self {
        Self {
            bridge: true,
            mouse: "auto".into(),
            gpm_socket: "/dev/gpmctl".into(),
            pointer_names: vec!["mios-vctl-pointer".into()],
            cell_px: [8, 16],
            keymap_argv: vec!["/usr/bin/less".into(), "-R".into(), "{file}".into()],
        }
    }
}
impl ConsoleConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !["auto", "gpm", "evdev", "off"].contains(&self.mouse.as_str()) {
            return Err("controller.console.mouse: auto, gpm, evdev or off".into());
        }
        if !self.gpm_socket.is_absolute() || self.cell_px.iter().any(|v| !(1..=256).contains(v)) {
            return Err("controller.console: gpm_socket is absolute and cell_px is 1..=256".into());
        }
        if self
            .pointer_names
            .iter()
            .any(|n| n.is_empty() || n.len() >= 80)
        {
            return Err("controller.console.pointer_names: evdev names (1..79 bytes)".into());
        }
        if self.keymap_argv.first().is_none_or(|p| !p.starts_with('/'))
            || !self.keymap_argv.iter().any(|a| a.contains("{file}"))
            || self.keymap_argv.iter().any(|a| a.contains('\0'))
        {
            return Err("controller.console.keymap_argv: an absolute program and one argument carrying {file}".into());
        }
        Ok(())
    }
}
fn capture_hold_ms() -> u64 {
    500
}
fn default_namespaces() -> Vec<String> {
    ["hypr", "exec", "quickshell", "mios", "tmux", "readline"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum RoomAction {
    Press(String),
    TapHold(Vec<String>),
}
impl RoomAction {
    /// (tap-or-press, hold)
    pub fn parts(&self) -> (&str, Option<&str>) {
        match self {
            Self::Press(a) => (a, None),
            Self::TapHold(v) => (
                v.first().map_or("", String::as_str),
                v.get(1).map(String::as_str),
            ),
        }
    }
}
/// A room action: `"none"`, or a valid action whose `hypr:` form the room dispatcher whitelists (runtime.rs).
pub fn validate_room_action(action: &str) -> Result<(), String> {
    if action == "none" {
        return Ok(());
    }
    validate_action(action)?;
    if let Some(verb) = action.strip_prefix("hypr:hypr3d:") {
        let name = verb.split_whitespace().next().unwrap_or("");
        if !ROOM_VERBS.contains(&name) {
            return Err(format!("unsupported room action {name}"));
        }
    }
    Ok(())
}
/// The Hypr3D verbs the compositor dispatcher may call (hl.plugin.hypr3d.<verb>); one list for validation and runtime.
pub const ROOM_VERBS: [&str; 13] = [
    "mode",
    "view",
    "crt",
    "grab",
    "resize",
    "fly",
    "posture",
    "click",
    "fullscreen",
    "jump",
    "cancel",
    "sprint",
    "recenter",
];
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GlobalConfig {
    pub enabled: bool,
    pub mod_key: String,
    pub bypass_mod: String,
    pub chord_sep: String,
    /// Every action is `<namespace>:<verb>` with a namespace from this SSOT list (key: and pointer: since I2).
    #[serde(default = "default_namespaces")]
    pub action_namespaces: Vec<String>,
    #[serde(default)]
    pub always_active_actions: Vec<String>,
    pub contexts: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub reserved_terminal: Vec<String>,
    #[serde(default)]
    pub bindings: Vec<Binding>,
    pub controller: ControllerConfig,
    pub vm: crate::vm::VmConfig,
    #[serde(default)]
    pub action_argv: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub planned_actions: Vec<String>,
    #[serde(default)]
    pub native_actions: BTreeMap<String, String>,
    #[serde(skip)]
    pub resolved_actions: BTreeMap<String, Vec<String>>,
    /// [keybindings].tmux_prefix: the prefix `tmux:key` sends with `send-keys -K`.
    #[serde(default)]
    pub tmux_prefix: String,
    /// The tmux prefix-table keys the SSOT binds ([keybindings.actions].key and [keybindings.tmux].bindings[].key).
    #[serde(default)]
    pub tmux_prefix_keys: BTreeSet<String>,
    /// [keybindings.tmux].menu_key (U1): prefix + this key opens the generated MiOS menu; `tmux:menu` sends it.
    #[serde(default)]
    pub tmux_menu_key: Option<String>,
    /// I4: [desktop.nested].registry_dir (under XDG_RUNTIME_DIR): live nested sessions and the input nodes assigned to
    /// them. The host bridge never opens an assigned node; `bridge --nested <seat>` opens only those.
    #[serde(default)]
    pub nested_registry: String,
    /// I4: [desktop.nested.devices].virtual_pad_name: a seat's agent pad (`{seat}`); the host bridge never owns one.
    #[serde(default)]
    pub seat_pad_name: String,
    #[serde(default)]
    pub shell_input_state_file: String,
    #[serde(default)]
    pub shell_input_state_interval_ms: u64,
    /// Derived from the layered ShaderGlass selector, not a keybinding-layer override.
    /// When absent/disabled the room retains its existing CRT controls.
    #[serde(skip)]
    pub shaderglass_native_enabled: bool,
}
impl GlobalConfig {
    pub fn load(root: Option<&Path>) -> Result<(Self, LegacyConfig), String> {
        Self::from_value(&mios_resolver::resolve_merged(root, false).map_err(|e| e.to_string())?)
    }
    pub fn from_value(v: &toml::Value) -> Result<(Self, LegacyConfig), String> {
        let section = v
            .get("keybindings")
            .and_then(|v| v.get("global"))
            .ok_or("missing [keybindings.global]; publish the schema before enabling inputd")?;
        let mut cfg: Self = section
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| e.to_string())?;
        cfg.resolve_actions(v)?;
        cfg.shaderglass_native_enabled = v
            .get("desktop")
            .and_then(|d| d.get("shaderglass"))
            .is_some_and(|glass| {
                glass.get("enabled").and_then(toml::Value::as_bool) == Some(true)
                    && glass.get("native_enabled").and_then(toml::Value::as_bool) == Some(true)
            });
        for binding in &mut cfg.bindings {
            binding.always_active = cfg.always_active_actions.contains(&binding.action);
        }
        cfg.resolve_tmux(v);
        let nested = v.get("desktop").and_then(|d| d.get("nested"));
        cfg.nested_registry = nested
            .and_then(|n| n.get("registry_dir"))
            .and_then(toml::Value::as_str)
            .unwrap_or("mios/nested-sessions")
            .to_owned();
        cfg.seat_pad_name = nested
            .and_then(|n| n.get("devices"))
            .and_then(|d| d.get("virtual_pad_name"))
            .and_then(toml::Value::as_str)
            .unwrap_or("MiOS Nested Pad {seat}")
            .to_owned();
        let dock = v.get("desktop").and_then(|d| d.get("dock"));
        cfg.controller.osk.ignore_keyboards = dock
            .and_then(|d| d.get("osk"))
            .and_then(|o| o.get("ignore_keyboards"))
            .and_then(toml::Value::as_array)
            .map(|ids| {
                ids.iter()
                    .map(|i| i.as_str().unwrap_or("").to_owned())
                    .collect()
            })
            .unwrap_or_default();
        cfg.shell_input_state_file = dock
            .and_then(|d| d.get("input_state_file"))
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned();
        cfg.shell_input_state_interval_ms = dock
            .and_then(|d| d.get("input_state_interval_ms"))
            .and_then(toml::Value::as_integer)
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(0);
        cfg.validate()?;
        cfg.controller.nav = crate::nav::NavConfig::from_value(
            cfg.controller.nav_table.as_ref(),
            &crate::nav::Ctx {
                namespaces: &cfg.action_namespaces,
                tmux_prefix_keys: &cfg.tmux_prefix_keys,
                contexts: &CONTEXTS,
                deadzone: cfg.controller.stick_deadzone,
            },
        )?;
        // P3: a healthy context worker refreshes a verified app before context_stale_ms expires it, so a held camera
        // profile never flickers back to the base profile between two verifications.
        let nav = &cfg.controller.nav;
        let budget = nav.app_poll_ms + nav.app_query_timeout_ms;
        if !nav.apps.is_empty() && budget >= cfg.controller.context_stale_ms {
            let stale = cfg.controller.context_stale_ms;
            cfg.controller.nav.app_failed(format!(
                "nav.app_poll_ms + nav.app_query_timeout_ms ({budget} ms) must stay below controller.context_stale_ms ({stale} ms)"
            ));
        }
        // App-only verbs use the exact startup resolver before check/reload can accept the app.
        // Every failure path must preserve a usable base controller.
        #[cfg(target_os = "linux")]
        if let Some(error) = cfg
            .controller
            .nav
            .unresolved_app_action(|action| crate::runtime::action_supported(&cfg, action))
        {
            cfg.controller.nav.app_failed(error);
        }
        let legacy: LegacyConfig = v
            .get("desktop")
            .and_then(|v| v.get("hyprland"))
            .and_then(|v| v.get("hypr3d"))
            .and_then(|v| v.get("controller"))
            .ok_or("missing native Hypr3D controller map")?
            .clone()
            .try_into()
            .map_err(|e: toml::de::Error| e.to_string())?;
        legacy.validate()?;
        if cfg.controller.global_capture_toggle {
            let codes = legacy
                .toggle_chord
                .iter()
                .map(|button| button_code(button))
                .collect::<Result<BTreeSet<_>, _>>()?;
            if legacy.toggle_chord.len() != 2
                || codes.len() != 2
                || codes.contains(&button_code(&cfg.controller.guide_button)?)
            {
                return Err(
                    "global capture toggle requires two distinct non-Guide controller buttons"
                        .into(),
                );
            }
        }
        if cfg.controller.window_zoom_chord.iter().any(|button| {
            legacy
                .toggle_chord
                .iter()
                .any(|capture| button_code(capture).ok() == button_code(button).ok())
        }) {
            return Err(
                "window zoom and capture chords must use separate controller buttons".into(),
            );
        }
        // The ownership contract is not a room binding: North captures, the toggle_chord (as a chord) toggles/releases.
        for button in cfg.controller.room.keys() {
            if button_code(button)? == button_code(&legacy.fullscreen_button)? {
                return Err(format!(
                    "room {button}: the capture button ({}) belongs to the ownership contract",
                    legacy.fullscreen_button
                ));
            }
            if let RoomAction::TapHold(_) = cfg.controller.room[button] {
                if legacy
                    .toggle_chord
                    .iter()
                    .any(|b| button_code(b).ok() == button_code(button).ok())
                {
                    return Err(format!("room {button}: a toggle_chord button fires one action on a clean release, not [tap, hold]"));
                }
            }
        }
        // The map text (`map --text`, the tmux:keymap popup) states the ownership gestures the router applies.
        cfg.controller.nav.gestures = crate::nav::MapGestures::new(
            &legacy.fullscreen_button,
            &legacy.toggle_chord,
            cfg.controller.global_capture_toggle,
            &cfg.controller.window_zoom_chord,
        );
        Ok((cfg, legacy))
    }
    fn resolve_tmux(&mut self, v: &toml::Value) {
        let kb = v.get("keybindings");
        self.tmux_prefix = kb
            .and_then(|k| k.get("tmux_prefix"))
            .and_then(toml::Value::as_str)
            .unwrap_or("C-b")
            .to_owned();
        let keys = |arr: Option<&toml::Value>| -> Vec<String> {
            arr.and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|a| {
                    a.get("key")
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        };
        self.tmux_menu_key = kb
            .and_then(|k| k.get("tmux"))
            .and_then(|t| t.get("menu_key"))
            .and_then(toml::Value::as_str)
            .map(str::to_owned);
        // Every prefix-table key the SSOT binds: actions, tmux bindings, the menu/launcher keys, the float keys and the
        // agent accept key (mios-unit-gen projects exactly these into the prefix table).
        let tmux = kb.and_then(|k| k.get("tmux"));
        let named = |t: Option<&toml::Value>, names: &[&str]| -> Vec<String> {
            names
                .iter()
                .filter_map(|n| {
                    t.and_then(|t| t.get(*n))
                        .and_then(toml::Value::as_str)
                        .map(str::to_owned)
                })
                .collect()
        };
        let float_keys: Vec<String> = tmux
            .and_then(|t| t.get("float"))
            .and_then(toml::Value::as_table)
            .into_iter()
            .flatten()
            .filter(|(k, _)| k.ends_with("_key"))
            .filter_map(|(_, v)| v.as_str().map(str::to_owned))
            .collect();
        self.tmux_prefix_keys = keys(kb.and_then(|k| k.get("actions")))
            .into_iter()
            .chain(keys(tmux.and_then(|t| t.get("bindings"))))
            .chain(named(tmux, &["menu_key", "launcher_key"]))
            .chain(float_keys)
            .chain(named(kb.and_then(|k| k.get("agent")), &["accept_key"]))
            .collect();
    }
    fn resolve_actions(&mut self, v: &toml::Value) -> Result<(), String> {
        // Reuse existing desktop launch definitions. A terminal entry must open
        // an emulator, not attach tmux to this daemon's null stdin.
        if let Some(actions) = v
            .get("keybindings")
            .and_then(|v| v.get("actions"))
            .and_then(toml::Value::as_array)
        {
            for action in actions {
                let id = action.get("id").and_then(toml::Value::as_str).unwrap_or("");
                let mapped = match id {
                    "terminal" => Some("exec:mios-terminal"),
                    // C-19 (I4): the system monitor is a MiOS action, not a shell IPC target.
                    "system" => Some("mios:system-monitor"),
                    _ => None,
                };
                if let (Some(mapped), Some(command)) = (
                    mapped,
                    action.get("desktop_command").and_then(toml::Value::as_str),
                ) {
                    self.resolved_actions
                        .insert(mapped.into(), command_argv(command)?);
                }
            }
        }
        if let Some(lock) = v
            .get("desktop")
            .and_then(|v| v.get("topbar"))
            .and_then(|v| v.get("commands"))
            .and_then(|v| v.get("lock"))
            .and_then(toml::Value::as_str)
        {
            self.resolved_actions
                .insert("quickshell:lock".into(), command_argv(lock)?);
        }
        if let Some(ipc) = v
            .get("desktop")
            .and_then(|v| v.get("screenshot"))
            .and_then(|v| v.get("shell_ipc"))
            .and_then(toml::Value::as_array)
        {
            let base = ipc
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or("shell_ipc requires string argv")
                })
                .collect::<Result<Vec<_>, _>>()?;
            if base.is_empty() {
                return Err("empty shell IPC argv".into());
            }
            for (action, target) in [
                ("quickshell:drawer-toggle", "drawer"),
                ("quickshell:launcher", "drawer"),
                ("quickshell:search-toggle", "search"),
                ("quickshell:notifications-toggle", "notifications"),
                ("quickshell:keymap-toggle", "keymap"),
            ] {
                let mut argv = base.clone();
                argv.extend([target.into(), "toggle".into()]);
                self.resolved_actions.insert(action.into(), argv);
            }
        }
        for (action, argv) in &self.action_argv {
            validate_action_in(action, &self.action_namespaces)?;
            if argv.is_empty() || argv.iter().any(|a| a.is_empty() || a.contains('\0')) {
                return Err(format!("invalid action argv: {action}"));
            }
            if self.planned_actions.contains(action) {
                return Err(format!("action both implemented and planned: {action}"));
            }
            self.resolved_actions.insert(action.clone(), argv.clone());
        }
        for (action, backend) in &self.native_actions {
            if action != "mios:vm-command-modifier"
                || backend != "hyprland"
                || self.action_argv.contains_key(action)
                || self.planned_actions.contains(action)
            {
                return Err(format!("unsupported native action realizer: {action}"));
            }
        }
        Ok(())
    }
    pub fn classify(&self, class: &str, room: bool) -> String {
        // The room owns unselected windows. Explicit native capture is
        // evaluated first by classify_window, never guessed from app class.
        if room {
            return "desktop-3d".into();
        }
        for context in ["vm-passthrough", "game"] {
            if self.matches(context, class) {
                return context.into();
            }
        }
        if self.matches("terminal", class) {
            "terminal".into()
        } else {
            "desktop-2d".into()
        }
    }
    pub fn classify_window(&self, class: Option<&str>, room: bool, captured: bool) -> String {
        if captured {
            return "app-capture".into();
        }
        class.map_or_else(
            || {
                if room {
                    "desktop-3d".into()
                } else {
                    "desktop-2d".into()
                }
            },
            |c| self.classify(c, room),
        )
    }
    fn matches(&self, context: &str, class: &str) -> bool {
        self.contexts.get(context).is_some_and(|patterns| {
            patterns
                .iter()
                .any(|p| Regex::new(&format!("^(?:{p})$")).is_ok_and(|r| r.is_match(class)))
        })
    }
    pub fn validate(&self) -> Result<(), String> {
        for action in &self.always_active_actions {
            if !self.resolved_actions.contains_key(action) {
                return Err("always_active_actions must name resolved desktop actions".into());
            }
        }
        let guide = &self.controller;
        if guide.guide_double_press_ms != 0 && !(80..=1000).contains(&guide.guide_double_press_ms) {
            return Err("controller.guide_double_press_ms must be zero or 80..1000".into());
        }
        if guide.guide_double_press_ms != 0
            && !self
                .resolved_actions
                .contains_key(&guide.guide_double_press_action)
        {
            return Err(
                "controller.guide_double_press_action must name a resolved desktop action".into(),
            );
        }
        if !matches!(guide.guide_hold_action.as_str(), "" | "none")
            && !self.resolved_actions.contains_key(&guide.guide_hold_action)
        {
            return Err("controller.guide_hold_action must name a resolved desktop action".into());
        }
        if !self.shell_input_state_file.is_empty() {
            let name = &self.shell_input_state_file;
            if name.len() > 79
                || name.starts_with('.')
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            {
                return Err(
                    "desktop.dock.input_state_file must be a private runtime basename".into(),
                );
            }
            if !(1..=250).contains(&self.shell_input_state_interval_ms) {
                return Err("desktop.dock.input_state_interval_ms must be 1..250".into());
            }
        }
        if !(100..=3000).contains(&self.controller.capture_hold_ms) {
            return Err("capture_hold_ms must be 100..=3000".into());
        }
        if self.chord_sep.is_empty() {
            return Err("empty chord_sep".into());
        }
        {
            // Validate shape, not one fixed operator modifier.
            normalize_chord(&format!("{}+a", self.mod_key), &self.chord_sep)?;
            normalize_chord(&format!("{}+a", self.bypass_mod), &self.chord_sep)?;
        }
        for (context, patterns) in &self.contexts {
            if !CONTEXTS.contains(&context.as_str()) {
                return Err(format!("unknown context {context}"));
            }
            for p in patterns {
                Regex::new(&format!("^(?:{p})$")).map_err(|e| e.to_string())?;
            }
        }
        self.vm.validate()?;
        self.controller.osk.validate()?;
        self.controller.touchpad.validate()?;
        let c = &self.controller;
        let tag_ok = |t: &str| {
            !t.is_empty()
                && t.len() <= 64
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        if c.context_poll_ms == 0
            || c.context_poll_ms > 1000
            || c.context_stale_ms < c.context_poll_ms
            || c.context_stale_ms > 10000
            || !tag_ok(&c.capture_tag)
            || !tag_ok(&c.release_tag)
            || !tag_ok(&c.capture_fullscreen_tag)
        {
            return Err("invalid capture/context timing policy".into());
        }
        if c.capture_tag == c.release_tag
            || c.capture_tag == c.capture_fullscreen_tag
            || c.release_tag == c.capture_fullscreen_tag
        {
            return Err(
                "capture_tag, release_tag and capture_fullscreen_tag must be distinct".into(),
            );
        }
        if self.action_namespaces.is_empty()
            || self.action_namespaces.iter().any(|n| {
                n.is_empty()
                    || n == "input"
                    || !n
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
        {
            return Err("action_namespaces: lowercase names; input: is reserved for the bridge's own ownership verbs".into());
        }
        if c.capture_osd
            && (c.capture_osd_argv.is_empty()
                || !c.capture_osd_argv[0].starts_with('/')
                || c.capture_osd_argv.iter().any(|a| a.contains('\0'))
                || !c.capture_osd_argv.iter().any(|a| a.contains("{message}")))
        {
            return Err(
                "capture_osd_argv: an absolute program and one argument carrying {message}".into(),
            );
        }
        crate::sessions::validate(&c.sessions)?;
        c.console.validate()?;
        c.agent_pad.validate()?;
        c.teleport.validate()?;
        if c.clone_ff_effects_max > FF_MAX_EFFECTS {
            return Err(format!(
                "controller.clone_ff_effects_max: 0..={FF_MAX_EFFECTS} effects (the kernel's FF_MAX_EFFECTS; 0 turns rumble passthrough off)"
            ));
        }
        for (name, q) in &c.quirks {
            q.codes()
                .map_err(|e| format!("controller.quirks.{name}: {e}"))?;
            if q.drivers.is_empty() && q.ids.is_empty() {
                return Err(format!(
                    "controller.quirks.{name}: names no driver and no USB id"
                ));
            }
            for id in &q.ids {
                let ok = id.split_once(':').is_some_and(|(a, b)| {
                    a.len() == 4
                        && b.len() == 4
                        && u16::from_str_radix(a, 16).is_ok()
                        && u16::from_str_radix(b, 16).is_ok()
                });
                if !ok {
                    return Err(format!(
                        "controller.quirks.{name}: id {id:?} must be vvvv:pppp (hex)"
                    ));
                }
            }
        }
        let nested = Path::new(&self.nested_registry);
        if nested.is_absolute()
            || !nested
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
            || self.nested_registry.is_empty()
        {
            return Err("desktop.nested.registry_dir: a relative path without '..'".into());
        }
        if !self.seat_pad_name.contains("{seat}")
            || self.seat_pad_name.len() > 60
            || self.seat_pad_name.chars().any(char::is_control)
        {
            return Err(
                "desktop.nested.devices.virtual_pad_name: a printable evdev name with {seat}"
                    .into(),
            );
        }
        if c.recovery_argv.is_some() {
            return Err("controller recovery_argv is retired: serve exits or idles instead of starting a second pad owner".into());
        }
        if !(1..=1000).contains(&c.pointer_hz)
            || !c.stick_deadzone.is_finite()
            || !(0.0..1.0).contains(&c.stick_deadzone)
            || !c.pointer_max_speed_px.is_finite()
            || c.pointer_max_speed_px <= 0.0
            || c.pointer_max_speed_px_s
                .is_some_and(|v| !v.is_finite() || v <= 0.0)
            || c.pointer_response_exponent
                .is_some_and(|v| !v.is_finite() || v < 1.0)
            || !c.pointer_smoothing_ms.is_finite()
            || c.pointer_smoothing_ms < 0.0
            || !c.scroll_sensitivity.is_finite()
            || c.scroll_sensitivity < 0.0
        {
            return Err("invalid controller rate/deadzone/sensitivity".into());
        }
        // Stick pseudo-keys (LS_*/RS_*, I4) name stick flicks of the system layer only: button_code refuses them for
        // every other role (Guide, cursor, mode override, the room table, the legacy Hypr3D buttons, quirks).
        let real = button_code;
        real(&c.guide_button)?;
        real(&c.cursor_mode_button)?;
        if !c.window_zoom_chord.is_empty() {
            let codes = c
                .window_zoom_chord
                .iter()
                .map(|button| real(button))
                .collect::<Result<BTreeSet<_>, _>>()?;
            if c.window_zoom_chord.len() != 2
                || codes.len() != 2
                || codes.contains(&real(&c.guide_button)?)
            {
                return Err(
                    "window_zoom_chord requires two distinct non-Guide controller buttons".into(),
                );
            }
        }
        if c.scan_ms == 0
            || c.scan_ms > 60_000
            || c.debounce_ms == 0
            || !c.legacy_pad_state_path.is_absolute()
            || c.cursor_mode_contexts
                .iter()
                .any(|ctx| !CONTEXTS.contains(&ctx.as_str()))
        {
            return Err("invalid controller mode/timing/path".into());
        }
        if c.mode_override_chord.is_empty() {
            return Err("empty mode override chord".into());
        }
        let mut capture_contexts = BTreeSet::new();
        for context in &c.capture_navigation_contexts {
            // Structural validation runs before NavConfig is projected. Check
            // the source mapping here; its profile is validated by NavConfig.
            let configured = c
                .nav_table
                .as_ref()
                .and_then(|nav| nav.get("contexts"))
                .and_then(|contexts| contexts.get(context))
                .and_then(toml::Value::as_str)
                .is_some();
            if ![
                "desktop-2d",
                "terminal",
                "game",
                "vm-passthrough",
                "console",
            ]
            .contains(&context.as_str())
                || !configured
                || !capture_contexts.insert(context)
            {
                return Err(format!("controller.capture_navigation_contexts: {context:?} must name a unique configured window navigation context"));
            }
        }
        if !c.cursor_shape.is_empty()
            && (c.cursor_shape.len() > 64
                || !c
                    .cursor_shape
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
        {
            return Err(
                "controller.cursor_shape: empty or a cursor name [A-Za-z0-9_-]{1,64}".into(),
            );
        }
        if !c.virtual_pointer.is_empty()
            && (c.virtual_pointer.len() >= 80
                || !c.virtual_pointer.bytes().all(|b| (32..127).contains(&b)))
        {
            return Err(
                "controller.virtual_pointer: a printable ASCII evdev name under 80 bytes".into(),
            );
        }
        if !c.cursor_shape.is_empty() && c.virtual_pointer.is_empty() {
            return Err("controller.cursor_shape requires controller.virtual_pointer to identify its synthetic pointer".into());
        }
        for b in &c.mode_override_chord {
            real(b)?;
        }
        for (button, action) in &c.system_layer {
            // A button (Guide + button) or, since I4, a stick direction (Guide + one flick: LS_UP, RS_LEFT, ...).
            if system_layer_code(button)? == real(&c.guide_button)? {
                return Err(format!(
                    "system_layer {button}: the guide button is the layer's modifier"
                ));
            }
            validate_action_in(action, &self.action_namespaces)?;
        }
        for (button, value) in &c.room {
            let code = real(button).map_err(|e| format!("room {button}: {e}"))?;
            let (tap, hold) = value.parts();
            if let RoomAction::TapHold(v) = value {
                if v.len() != 2 {
                    return Err(format!(
                        "room {button}: [tap, hold] needs exactly two actions"
                    ));
                }
            }
            validate_room_action(tap).map_err(|e| format!("room {button}: {e}"))?;
            if let Some(hold) = hold {
                validate_room_action(hold).map_err(|e| format!("room {button}: {e}"))?;
                if code == button_code(&c.guide_button)? {
                    return Err(format!(
                        "room {button}: Guide is a tap (its hold is the system layer)"
                    ));
                }
            }
        }
        let mut ids = BTreeSet::new();
        for b in &self.bindings {
            if b.id.is_empty()
                || !b
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                || !ids.insert(&b.id)
            {
                return Err(format!("invalid/duplicate binding id {}", b.id));
            }
            if !(1..=4).contains(&b.tier) || !["host", "app"].contains(&b.scope.as_str()) {
                return Err(format!("invalid tier/scope in {}", b.id));
            }
            for ctx in b.contexts.iter().chain(&b.passthrough) {
                if !CONTEXTS.contains(&ctx.as_str()) {
                    return Err(format!("unknown context {ctx}"));
                }
            }
            normalize_chord(&b.chord, &self.chord_sep)?;
            validate_action_in(&b.action, &self.action_namespaces)?;
            if let Some(bypass) = &b.bypass {
                let n = normalize_chord(bypass, &self.chord_sep)?;
                if !n.starts_with(&format!("{}+", self.bypass_mod)) {
                    return Err(format!("bypass must use bypass_mod: {}", b.id));
                }
            }
            if b.active_in("vm-passthrough")
                && !b.always_active
                && !b.chord.starts_with(&format!("{}+", self.bypass_mod))
                && !b.chord.starts_with("BTN_")
            {
                return Err(format!("VM host binding lacks escape modifier: {}", b.id));
            }
            let n = normalize_chord(&b.chord, &self.chord_sep)?;
            if b.active_in("terminal")
                && self.reserved_terminal.iter().any(|r| {
                    normalize_chord(r, &self.chord_sep)
                        .is_ok_and(|r| n == r || n.starts_with(&format!("{r}{}", self.chord_sep)))
                })
            {
                return Err(format!("terminal owns {}", b.chord));
            }
            if b.active_in("terminal")
                && [
                    "CTRL+c", "CTRL+z", "CTRL+d", "CTRL+\\", "CTRL+a", "CTRL+e", "CTRL+k",
                    "CTRL+u", "CTRL+w", "CTRL+r", "CTRL+b", "CTRL+s",
                ]
                .iter()
                .any(|p| n == *p || n.starts_with(&format!("{p}{}", self.chord_sep)))
            {
                return Err(format!("terminal owns {}", b.chord));
            }
        }
        for (i, a) in self.bindings.iter().enumerate() {
            for b in &self.bindings[i + 1..] {
                if a.scope != b.scope || a.scope != "host" {
                    continue;
                }
                let effective = CONTEXTS
                    .iter()
                    .any(|ctx| a.active_in(ctx) && b.active_in(ctx));
                if !effective {
                    continue;
                }
                for ca in std::iter::once(&a.chord).chain(a.bypass.iter()) {
                    for cb in std::iter::once(&b.chord).chain(b.bypass.iter()) {
                        let ca = normalize_chord(ca, &self.chord_sep)?;
                        let cb = normalize_chord(cb, &self.chord_sep)?;
                        if ca == cb
                            || ca.starts_with(&format!("{cb}{}", self.chord_sep))
                            || cb.starts_with(&format!("{ca}{}", self.chord_sep))
                        {
                            return Err(format!("collision: {} and {}", a.id, b.id));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
pub fn validate_action(action: &str) -> Result<(), String> {
    validate_action_in(action, &default_namespaces())
}
/// An action is `<namespace>:<verb>` with a namespace from [keybindings.global].action_namespaces.
pub fn validate_action_in(action: &str, namespaces: &[String]) -> Result<(), String> {
    let (namespace, verb) = action
        .split_once(':')
        .ok_or_else(|| format!("action needs namespace: {action}"))?;
    if !namespaces.iter().any(|n| n == namespace)
        || verb.is_empty()
        || action.chars().any(|c| c.is_control())
    {
        return Err(format!("invalid action {action}"));
    }
    Ok(())
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct LegacyConfig {
    pub enabled: bool,
    pub toggle_chord: Vec<String>,
    pub deadzone: f64,
    pub sensitivity: f64,
    pub move_sensitivity: f64,
    pub camera_sensitivity: f64,
    pub invert_y: bool,
    pub dpad_enabled: bool,
    pub fallback_axes: Vec<String>,
    pub grab_button: String,
    pub grab_axis: String,
    pub resize_button: String,
    pub resize_axis: String,
    pub trigger_threshold: f64,
    pub view_mode_button: String,
    pub jump_button: String,
    pub double_press_ms: u64,
    pub crouch_button: String,
    pub fullscreen_button: String,
    pub shaderglass_toggle_button: String,
    pub shaderglass_cycle_button: String,
}
impl LegacyConfig {
    fn validate(&self) -> Result<(), String> {
        if self.toggle_chord.len() < 2
            || self.fallback_axes.len() != 2
            || self.double_press_ms == 0
            || !self.deadzone.is_finite()
            || !(0.0..=1.0).contains(&self.deadzone)
            || !self.trigger_threshold.is_finite()
            || !(0.0..=1.0).contains(&self.trigger_threshold)
        {
            return Err("invalid legacy controller ranges".into());
        }
        // Real buttons only: a stick pseudo-key (LS_*/RS_*) is a system-layer key, never the toggle chord (the
        // universal held-L3+R3 release), the North capture or any other role a device must be able to press.
        for (field, b) in self
            .toggle_chord
            .iter()
            .map(|b| ("toggle_chord", b.as_str()))
            .chain([
                ("grab_button", self.grab_button.as_str()),
                ("resize_button", &self.resize_button),
                ("view_mode_button", &self.view_mode_button),
                ("jump_button", &self.jump_button),
                ("crouch_button", &self.crouch_button),
                ("fullscreen_button", &self.fullscreen_button),
                ("shaderglass_toggle_button", &self.shaderglass_toggle_button),
                ("shaderglass_cycle_button", &self.shaderglass_cycle_button),
            ])
        {
            button_code(b)
                .map_err(|e| format!("desktop.hyprland.hypr3d.controller.{field}: {e}"))?;
        }
        for a in self
            .fallback_axes
            .iter()
            .map(String::as_str)
            .chain([self.grab_axis.as_str(), &self.resize_axis])
        {
            axis_code(a)?;
        }
        for v in [
            self.sensitivity,
            self.move_sensitivity,
            self.camera_sensitivity,
        ] {
            if !v.is_finite() || v < 0.0 {
                return Err("invalid legacy sensitivity".into());
            }
        }
        Ok(())
    }
}

fn command_argv(command: &str) -> Result<Vec<String>, String> {
    let args = shlex::split(command).ok_or("malformed desktop command quoting")?;
    if args.is_empty() || args.iter().any(|s| s.contains('\0')) {
        return Err("empty/invalid desktop command argv".into());
    }
    if args
        .iter()
        .any(|s| ["|", "||", "&&", ";", ">", "<", "&"].contains(&s.as_str()))
    {
        return Err("input action needs a direct executable argv, not shell operators".into());
    }
    Ok(args)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub fn fixture() -> (GlobalConfig, LegacyConfig) {
        let mut v: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let section: toml::Value = r#"
[keybindings.global]
enabled=true
mod_key="SUPER"
bypass_mod="SUPER+CTRL"
chord_sep=" "
[keybindings.global.contexts]
terminal=["Alacritty"]
vm-passthrough=["looking-glass-client"]
game=["steam_app_.*"]
[keybindings.global.controller]
enabled=true
exclusive_grab=false
guide_button="BTN_MODE"
mode_override_chord=["BTN_MODE","BTN_SELECT"]
pointer_hz=250
stick_deadzone=0.12
pointer_max_speed_px=18.0
scroll_sensitivity=45.0
cursor_mode_button="BTN_START"
cursor_mode_contexts=["desktop-2d","desktop-3d","terminal"]
legacy_pad_state_path="/tmp/mios-hypr3d-pad.bin"
debounce_ms=250
scan_ms=2000
captured_system_layer=false
capture_fullscreen=true
capture_tag="mios-input-captured"
release_tag="mios-input-released"
capture_fullscreen_tag="mios-input-fullscreen"
context_poll_ms=50
context_stale_ms=1000
[keybindings.global.controller.system_layer]
BTN_TL="hypr:workspace e-1"
BTN_TR="hypr:workspace e+1"
"#
        .parse()
        .unwrap();
        let vm = v["keybindings"]["global"]["vm"].clone();
        v["keybindings"]
            .as_table_mut()
            .unwrap()
            .insert("global".into(), section["keybindings"]["global"].clone());
        v["keybindings"]["global"]
            .as_table_mut()
            .unwrap()
            .insert("vm".into(), vm);
        GlobalConfig::from_value(&v).unwrap()
    }
    /// The fixture plus the vendor nav tables, key:/pointer: namespaces and the vendor tmux prefix keys (step I2).
    pub fn fixture_nav() -> (GlobalConfig, LegacyConfig) {
        fixture_nav_with(|_| {})
    }
    pub fn fixture_nav_with(edit: impl FnOnce(&mut toml::Value)) -> (GlobalConfig, LegacyConfig) {
        try_fixture_nav_with(edit).unwrap()
    }
    pub fn try_fixture_nav_with(
        edit: impl FnOnce(&mut toml::Value),
    ) -> Result<(GlobalConfig, LegacyConfig), String> {
        GlobalConfig::from_value(&fixture_nav_value(edit))
    }
    /// The merged SSOT value behind fixture_nav (before GlobalConfig parses it).
    pub fn fixture_nav_value(edit: impl FnOnce(&mut toml::Value)) -> toml::Value {
        let vendor: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let (cfg, _) = fixture();
        let mut v = vendor.clone();
        let mut global = toml::Value::try_from(&cfg).unwrap();
        let g = global.as_table_mut().unwrap();
        g.remove("tmux_prefix");
        g.remove("tmux_prefix_keys");
        g.remove("tmux_menu_key");
        g.insert(
            "action_namespaces".into(),
            vendor["keybindings"]["global"]["action_namespaces"].clone(),
        );
        let action_argv = g
            .entry("action_argv")
            .or_insert_with(|| toml::Value::Table(Default::default()))
            .as_table_mut()
            .unwrap();
        for (action, argv) in vendor["keybindings"]["global"]["action_argv"]
            .as_table()
            .unwrap()
        {
            action_argv
                .entry(action.clone())
                .or_insert_with(|| argv.clone());
        }
        let c = g.get_mut("controller").unwrap().as_table_mut().unwrap();
        c.insert(
            "nav".into(),
            vendor["keybindings"]["global"]["controller"]["nav"].clone(),
        );
        c.insert(
            "cursor_mode_contexts".into(),
            vendor["keybindings"]["global"]["controller"]["cursor_mode_contexts"].clone(),
        );
        v["keybindings"]
            .as_table_mut()
            .unwrap()
            .insert("global".into(), global);
        edit(&mut v);
        v
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn vendor_navigation_fixture_keeps_its_implemented_media_and_volume_handlers() {
        let (cfg, _) = fixture_nav();
        for action in [
            "mios:volume up",
            "mios:volume down",
            "mios:media previous",
            "mios:media next",
        ] {
            let argv = crate::runtime::configured_command(action, &cfg).unwrap();
            assert_eq!(argv, cfg.action_argv[action]);
            assert!(matches!(
                argv[0].as_str(),
                "/usr/bin/wpctl" | "/usr/bin/playerctl"
            ));
        }
        assert!(crate::runtime::unsupported_actions(&cfg).is_empty());
    }
    /// The twelve camera rows every `mon_*` profile restates (protocol P1).
    const MON_ROWS: &str = r#"LS_LEFT = "key:ALT+4"
LS_RIGHT = "key:ALT+6"
LS_UP = "key:ALT+8"
LS_DOWN = "key:ALT+2"
RS_LEFT = "key:ALT+7"
RS_RIGHT = "key:ALT+9"
RS_UP = "key:ALT+3"
RS_DOWN = "key:ALT+1"
BTN_TL2 = "key:ALT+MINUS"
BTN_TR2 = "key:ALT+EQUAL"
BTN_THUMBL = "key:ALT+z"
BTN_THUMBR = "key:ALT+5"
"#;
    /// Protocol P1's tables, verbatim, as the GAME lane lands them under [keybindings.global.controller.nav] (G2).
    pub fn mon_nav_tables() -> toml::Value {
        let mut text = r#"app_poll_ms = 250
app_query_timeout_ms = 150
[apps.mon]
exe = ["/usr/bin/mios-mons"]
camera = true
contexts = { terminal = "mon", console = "mon_console" }
# The spec's multi-line inline `repeat = { ... }` is not TOML 1.0 (inline tables are one line): a sub-table.
[apps.mon.repeat]
LS_UP = [200, 70]
LS_DOWN = [200, 70]
LS_LEFT = [200, 70]
LS_RIGHT = [200, 70]
RS_UP = [200, 70]
RS_DOWN = [200, 70]
RS_LEFT = [200, 70]
RS_RIGHT = [200, 70]
BTN_TL2 = [250, 90]
BTN_TR2 = [250, 90]
"#
        .to_owned();
        for (profile, base) in [
            ("mon_tmux", "terminal_tmux"),
            ("mon_plain", "terminal_plain"),
            ("mon_console_tmux", "console_tmux"),
            ("mon_console_plain", "console_plain"),
        ] {
            text += &format!("[{profile}]\ninherits = \"{base}\"\n{MON_ROWS}");
        }
        text.parse().unwrap()
    }
    /// The vendor nav fixture plus the P1 app layer, then `edit`.
    pub fn try_fixture_mon_with(
        edit: impl FnOnce(&mut toml::Value),
    ) -> Result<(GlobalConfig, LegacyConfig), String> {
        try_fixture_nav_with(|v| {
            let nav = v["keybindings"]["global"]["controller"]["nav"]
                .as_table_mut()
                .unwrap();
            for (k, t) in mon_nav_tables().as_table().unwrap() {
                nav.insert(k.clone(), t.clone());
            }
            edit(v);
        })
    }
    pub fn fixture_mon() -> (GlobalConfig, LegacyConfig) {
        try_fixture_mon_with(|_| {}).unwrap()
    }
    /// Root ruling: the per-user candidate is an explicit registration in the user tier of the layered TOML. A sparse
    /// user file adds `user_exe` and inherits the vendor app (exe, contexts, repeat), through the resolver's merge.
    #[test]
    fn user_exe_is_an_explicit_layered_registration() {
        let dir = tempfile::tempdir().unwrap();
        let (vendor, user) = (dir.path().join("vendor.toml"), dir.path().join("user.toml"));
        let value = fixture_nav_value(|v| {
            let nav = v["keybindings"]["global"]["controller"]["nav"]
                .as_table_mut()
                .unwrap();
            for (k, t) in mon_nav_tables().as_table().unwrap() {
                nav.insert(k.clone(), t.clone());
            }
        });
        std::fs::write(&vendor, toml::to_string(&value).unwrap()).unwrap();
        let sample = "/home/mios/.local/bin/mios-mons-sample";
        std::fs::write(
            &user,
            format!("[keybindings.global.controller.nav.apps.mon]\nuser_exe = [\"{sample}\"]\n"),
        )
        .unwrap();
        let merged = mios_resolver::layers::merge_layer_files(&[&vendor, &user]).unwrap();
        let (cfg, _) = GlobalConfig::from_value(&merged).unwrap();
        let mon = &cfg.controller.nav.apps["mon"];
        assert_eq!(mon.user_exe, [sample]);
        assert_eq!(mon.exe, ["/usr/bin/mios-mons"], "the vendor list is kept");
        assert!(mon.camera && mon.contexts.contains_key("terminal") && !mon.repeat.is_empty());
        let (vendor_only, _) = GlobalConfig::from_value(
            &mios_resolver::layers::merge_layer_files(&[&vendor]).unwrap(),
        )
        .unwrap();
        assert!(
            vendor_only.controller.nav.apps["mon"].user_exe.is_empty(),
            "absent = none"
        );
        // An invalid registration (relative, a basename) is reported and drops only the app layer.
        for bad in [
            "mios-mons-sample",
            "~/.local/bin/mios-mons-sample",
            "/a/../b",
        ] {
            std::fs::write(
                &user,
                format!("[keybindings.global.controller.nav.apps.mon]\nuser_exe = [\"{bad}\"]\n"),
            )
            .unwrap();
            let merged = mios_resolver::layers::merge_layer_files(&[&vendor, &user]).unwrap();
            let (cfg, _) = GlobalConfig::from_value(&merged).unwrap();
            let nav = &cfg.controller.nav;
            assert!(
                nav.apps.is_empty()
                    && nav
                        .app_error
                        .as_deref()
                        .is_some_and(|e| e.contains("user_exe")),
                "{bad}: {:?}",
                nav.app_error
            );
            assert_eq!(
                nav.profile_name("terminal", true).as_deref(),
                Some("terminal_tmux"),
                "base navigation keeps working"
            );
        }
    }
    /// Root ruling (backward compatibility): an invalid apps/app_* row is rejected and reported WITHOUT disabling the
    /// base navigation (negative: make the app layer's error fatal again in NavConfig::from_value).
    #[test]
    fn an_invalid_app_layer_never_disables_base_navigation() {
        for edit in [
            |v: &mut toml::Value| {
                v["keybindings"]["global"]["controller"]["nav"]["app_poll_ms"] = 49.into()
            },
            |v: &mut toml::Value| {
                v["keybindings"]["global"]["controller"]["nav"]["apps"]["mon"]["exe"] =
                    toml::Value::Array(vec!["relative/x".into()])
            },
            |v: &mut toml::Value| {
                v["keybindings"]["global"]["controller"]["nav"]["mon_tmux"]["RS_UP"] =
                    "tmux:focus up".into()
            },
            |v: &mut toml::Value| {
                v["keybindings"]["global"]["controller"]["nav"]["apps"]["mon"]["contexts"]
                    ["terminal"] = "missing".into()
            },
        ] {
            let (cfg, legacy) = try_fixture_mon_with(edit).expect("the policy still loads");
            let nav = &cfg.controller.nav;
            assert!(nav.apps.is_empty() && nav.app_error.is_some(), "reported");
            assert_eq!(
                nav.profile_name("terminal", true).as_deref(),
                Some("terminal_tmux")
            );
            assert_eq!(
                nav.profile_name("desktop-2d", false).as_deref(),
                Some("desktop")
            );
            assert_eq!(
                nav.app_profile("mon", "terminal", true),
                None,
                "no camera layer"
            );
            assert!(legacy.validate().is_ok());
        }
        // A base-navigation row stays a load error, as before.
        assert!(try_fixture_mon_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["repeat"]
                .as_table_mut()
                .unwrap()
                .insert(
                    "RS_UP".into(),
                    toml::Value::Array(vec![200.into(), 70.into()]),
                );
        })
        .is_err());
    }
    fn vendor_with_room(extra: &str) -> Result<(GlobalConfig, LegacyConfig), String> {
        let mut v: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let room: toml::Value = extra.parse().unwrap();
        v["keybindings"]["global"]["controller"]
            .as_table_mut()
            .unwrap()
            .insert("room".into(), room);
        GlobalConfig::from_value(&v)
    }
    fn vendor_with(
        edit: impl FnOnce(&mut toml::Value),
    ) -> Result<(GlobalConfig, LegacyConfig), String> {
        let mut v: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        edit(&mut v);
        GlobalConfig::from_value(&v)
    }
    fn controller(v: &mut toml::Value) -> &mut toml::value::Table {
        v["keybindings"]["global"]["controller"]
            .as_table_mut()
            .unwrap()
    }
    /// [keybindings.global.controller.touchpad]: the shipped table turns the Guide touchpad mirror on (Kabu, Dec 22:
    /// controller touch inputs get multi-touch gestures globally), a value outside its range refuses the file, and an
    /// older mios.toml with no table keeps the mirror off.
    #[test]
    fn the_shipped_touchpad_mirror_loads_and_a_bad_finger_count_is_refused() {
        let (g, _) = vendor_with(|_| {}).unwrap();
        assert!(g.controller.touchpad.guide_mirror);
        assert_eq!(g.controller.touchpad.extra_fingers, 2);
        assert_eq!(g.controller.touchpad.finger_spacing_mm, 10);
        assert_eq!(g.controller.touchpad.width_mm, 52);
        let (g, _) = vendor_with(|v| {
            controller(v).remove("touchpad");
        })
        .unwrap();
        assert_eq!(g.controller.touchpad, TouchpadConfig::default());
        assert!(!g.controller.touchpad.guide_mirror);
        for (key, bad) in [
            ("extra_fingers", 0),
            ("extra_fingers", 4),
            ("finger_spacing_mm", 2),
            ("width_mm", 10),
        ] {
            let e = vendor_with(|v| {
                controller(v)["touchpad"]
                    .as_table_mut()
                    .unwrap()
                    .insert(key.into(), toml::Value::Integer(bad));
            })
            .unwrap_err();
            assert!(e.contains(key), "{key}={bad}: {e}");
        }
    }
    /// `map --text` (the tmux:keymap popup) states the ownership gestures the router applies: the shipped L3+R3
    /// attach/detach and Select+Start zoom, and neither once a tier turns them off. It used to infer them from
    /// start_options, so the popup claimed attach/detach and zoom that did not exist.
    #[test]
    fn map_text_states_the_live_ownership_gestures() {
        let line = |t: &str, start: &str| {
            t.lines()
                .find(|l| l.starts_with(start))
                .unwrap_or_else(|| panic!("no {start:?} line in {t}"))
                .to_owned()
        };
        let (g, _) = vendor_with(|_| {}).unwrap();
        let t = g.controller.nav.text(g.controller.capture_hold_ms);
        assert_eq!(
            line(&t, "North captures"),
            "North captures the focused window, L3+R3 tapped together attaches or detaches it (detaching returns the pointer); Select+Start zooms it."
        );
        assert_eq!(
            line(&t, "Console shares"),
            "Console shares North capture, L3+R3 attach/detach, Select+Start focused-window zoom, and distinct view/options controls."
        );
        let (g, _) = vendor_with(|v| {
            let c = controller(v);
            c.insert("global_capture_toggle".into(), false.into());
            c.insert("window_zoom_chord".into(), toml::Value::Array(vec![]));
        })
        .unwrap();
        assert!(g.controller.nav.start_options);
        let t = g.controller.nav.text(g.controller.capture_hold_ms);
        assert_eq!(
            line(&t, "North captures"),
            "North captures the focused window, a held L3+R3 releases it."
        );
        assert_eq!(
            line(&t, "Console shares"),
            "Console shares North capture, held L3+R3 release, and distinct view/options controls."
        );
    }
    /// keybinds.md §3.1/§3.2: the rows for the inputs MiOS owns (Start, Select, the Guide tap, the sticks, triggers
    /// and bumpers, and the uncaptured L3+R3 tap) are derived here from the shipped SSOT column by column, through one
    /// phrase per SSOT action, and every doc cell must state it. A cell may add a parenthetical or a comma clause.
    /// A changed SSOT row fails until the doc row says what the pad now does.
    #[test]
    fn keybinds_md_controller_tables_match_the_shipped_ssot() {
        use crate::nav::{Input, Profile, Value};
        let doc = include_str!("../../../../usr/share/doc/mios/keybinds.md");
        let (g, l) = vendor_with(|_| {}).unwrap();
        let c = &g.controller;
        let nav = &c.nav;
        let phrase = |a: &str| -> String {
            match a {
                "none" => "none",
                "pointer:cursor" => "cursor on",
                "key:COMPOSE" => "context menu",
                "quickshell:keymap-toggle" => "overlay",
                "quickshell:drawer-toggle" => "app drawer",
                "tmux:menu" => "the tmux-os launcher",
                "tmux:key w" => "session tree",
                "tmux:keymap" => "bindings popup",
                "tmux:key p" => "previous tmux window",
                "tmux:key n" => "next tmux window",
                "key:CTRL+SHIFT+TAB" => "previous tab",
                "key:CTRL+TAB" => "next tab",
                "key:SHIFT+PAGEUP" => "page up",
                "key:SHIFT+PAGEDOWN" => "page down",
                "key:PAGEUP" => "PageUp",
                "key:PAGEDOWN" => "PageDown",
                "hypr:hypr3d:view" => "camera view",
                "mios:system-monitor" => "system monitor",
                "hypr:workspace e-1" => "previous workspace",
                "hypr:workspace e+1" => "next workspace",
                "hypr:movetoworkspace e-1" => "move window to previous workspace",
                "hypr:movetoworkspace e+1" => "move window to next workspace",
                other => panic!(
                    "no keybinds.md phrase for {other}: add one here and state it in the doc"
                ),
            }
            .into()
        };
        let value = |v: Option<&Value>| match v {
            Some(Value::Press(a)) => phrase(a),
            Some(Value::TapHold(t, h)) => format!("{} · {}", phrase(t), phrase(h)),
            None => phrase("none"),
        };
        let stick = |dirs: [&str; 4]| -> String {
            match dirs {
                ["pointer:wheel-up", "pointer:wheel-down", "pointer:hwheel-left", "pointer:hwheel-right"] => "scroll",
                ["hypr:movefocus up", "hypr:movefocus down", "hypr:movefocus left", "hypr:movefocus right"] => "focus window",
                ["tmux:focus up", "tmux:focus down", "tmux:focus left", "tmux:focus right"] => "focus pane",
                ["tmux:page-up", "tmux:page-down", "none", "none"] => "page up/down",
                ["key:UP", "key:DOWN", "key:LEFT", "key:RIGHT"] => "arrows",
                ["none", "none", "none", "none"] => "none",
                ["mios:volume up", "mios:volume down", "mios:media previous", "mios:media next"] => "volume and media",
                ["hypr:movewindow up", "hypr:movewindow down", "hypr:movewindow left", "hypr:movewindow right"] => "move window",
                other => panic!("no keybinds.md stick phrase for {other:?}"),
            }
            .into()
        };
        let input = |name: &str| Input::parse(name).unwrap();
        let profile = |context: &str, tmux: bool| -> &Profile {
            &nav.profiles[&nav.profile_name(context, tmux).unwrap()]
        };
        let directions = |side: &str, get: &dyn Fn(&str) -> String| {
            let [u, d, l, r] =
                ["UP", "DOWN", "LEFT", "RIGHT"].map(|dir| get(&format!("{side}_{dir}")));
            stick([&u, &d, &l, &r])
        };
        let nav_stick = |p: &Profile, side: &str| {
            directions(side, &|name| match p.get(&input(name)) {
                Some(Value::Press(a)) => a.clone(),
                other => panic!("{name}: a stick direction is one action, got {other:?}"),
            })
        };
        let layer = |name: &str| c.system_layer.get(name).cloned().unwrap_or("none".into());
        let room = |name: &str| match c.room.get(name).map(RoomAction::parts) {
            Some((tap, Some(hold))) => format!("{} · {}", phrase(tap), phrase(hold)),
            Some((tap, None)) => phrase(tap),
            None => phrase("none"),
        };
        // Router semantics the SSOT names by button: ShaderGlass/CRT on the bumpers, clicks and grab/resize on the
        // triggers, Start's cursor toggle, a consumed contract action on a VT.
        let bumper = |button: &str, room: bool| -> String {
            let (glass, crt) = if button == l.shaderglass_cycle_button {
                ("ShaderGlass cycle", "CRT cycle")
            } else if button == l.shaderglass_toggle_button {
                ("ShaderGlass toggle", "CRT toggle")
            } else {
                panic!("{button} is no ShaderGlass button")
            };
            (if room { crt } else { glass }).into()
        };
        let vt_bumper = |button: &str| {
            let action = if button == l.shaderglass_cycle_button {
                "mios:shaderglass cycle"
            } else {
                "mios:shaderglass toggle"
            };
            match crate::router::console_action(&g, true, action.into()).as_str() {
                "none" => "consumed".to_owned(),
                native => phrase(native),
            }
        };
        let trigger = |button: &str, room: bool| -> String {
            match (button == l.resize_button, button == l.grab_button, room) {
                (true, _, false) => "right click",
                (_, true, false) => "left click",
                (true, _, true) => "resize",
                (_, true, true) => "grab",
                _ => panic!("{button} is neither the grab nor the resize button"),
            }
            .into()
        };
        assert_eq!(c.cursor_mode_button, "BTN_START");
        let attach = if c.global_capture_toggle {
            "attach or detach the focused window"
        } else {
            "enter the room"
        };
        let mut want: Vec<(&str, &str, &str, String)> = Vec::new();
        // §3.1, the uncaptured desktop columns.
        let desktop = [
            ("2D app", profile("desktop-2d", false)),
            ("Terminal with tmux", profile("terminal", true)),
            ("Terminal without tmux", profile("terminal", false)),
        ];
        for (column, p) in desktop {
            for (row, cell) in [
                ("Start", value(p.get(&input("BTN_START")))),
                ("Select", value(p.get(&input("BTN_SELECT")))),
                ("Guide tap", value(p.get(&input("BTN_MODE")))),
                ("Left stick", nav_stick(p, "LS")),
                ("Right stick", nav_stick(p, "RS")),
                ("LT", value(p.get(&input("BTN_TL2")))),
                ("RT", value(p.get(&input("BTN_TR2")))),
                ("LB", bumper("BTN_TL", false)),
                ("RB", bumper("BTN_TR", false)),
                ("L3+R3 tap", attach.into()),
            ] {
                want.push(("### 3.1", column, row, cell));
            }
        }
        for (row, cell) in [
            ("Start", "cursor off".into()),
            ("Select", "as the context".into()),
            ("Guide tap", "as the context".into()),
            ("Left stick", nav_stick(profile("desktop-2d", false), "LS")),
            ("Right stick", "pointer".into()),
            ("LT", trigger("BTN_TL2", false)),
            ("RT", trigger("BTN_TR2", false)),
            ("LB", bumper("BTN_TL", false)),
            ("RB", bumper("BTN_TR", false)),
            ("L3+R3 tap", attach.into()),
        ] {
            want.push(("### 3.1", "Cursor mode", row, cell));
        }
        for (row, cell) in [
            ("Start", "room cursor/camera".into()),
            ("Select", room("BTN_SELECT")),
            ("Guide tap", room("BTN_MODE")),
            ("LT", trigger("BTN_TL2", true)),
            ("RT", trigger("BTN_TR2", true)),
            ("LB", bumper("BTN_TL", true)),
            ("RB", bumper("BTN_TR", true)),
            (
                "L3+R3 tap",
                if c.global_capture_toggle {
                    attach.into()
                } else {
                    "leave the room".into()
                },
            ),
        ] {
            want.push(("### 3.1", "Hypr3D room", row, cell));
        }
        // §3.2: captured, half-capture, the Guide layer and the VT profiles.
        for row in [
            "Start",
            "Select",
            "Left stick",
            "Right stick",
            "LT",
            "RT",
            "LB",
            "RB",
        ] {
            want.push(("### 3.2", "Captured app", row, "app".into()));
        }
        want.push((
            "### 3.2",
            "Captured app",
            "Guide tap",
            "replayed to app".into(),
        ));
        for (row, cell) in [
            (
                "Start",
                if nav.start_options {
                    "app"
                } else {
                    "back to full capture"
                }
                .into(),
            ),
            ("Select", "app".into()),
            ("Guide tap", "replayed to app".into()),
            ("Left stick", "scroll".into()),
            ("Right stick", "pointer".into()),
            ("LT", trigger("BTN_TL2", false)),
            ("RT", trigger("BTN_TR2", false)),
            ("LB", "app".into()),
            ("RB", "app".into()),
        ] {
            want.push(("### 3.2", "Half-capture", row, cell));
        }
        assert!(c.mode_override_chord.contains(&"BTN_SELECT".to_owned()));
        for (row, cell) in [
            ("Start", phrase(&layer("BTN_START"))),
            ("Select", "cursor mode / half-capture".into()),
            ("Guide tap", "(modifier)".into()),
            ("Left stick", directions("LS", &layer)),
            ("Right stick", directions("RS", &layer)),
            ("LT", phrase(&layer("BTN_TL2"))),
            ("RT", phrase(&layer("BTN_TR2"))),
            ("LB", phrase(&layer("BTN_TL"))),
            ("RB", phrase(&layer("BTN_TR"))),
        ] {
            want.push(("### 3.2", "Guide held (desktop)", row, cell));
        }
        for (column, p) in [
            ("VT with tmux", profile("console", true)),
            ("VT without tmux", profile("console", false)),
        ] {
            for (row, cell) in [
                ("Start", value(p.get(&input("BTN_START")))),
                ("Select", value(p.get(&input("BTN_SELECT")))),
                ("Guide tap", value(p.get(&input("BTN_MODE")))),
                ("Left stick", nav_stick(p, "LS")),
                ("Right stick", nav_stick(p, "RS")),
                ("LT", value(p.get(&input("BTN_TL2")))),
                ("RT", value(p.get(&input("BTN_TR2")))),
                ("LB", vt_bumper("BTN_TL")),
                ("RB", vt_bumper("BTN_TR")),
            ] {
                want.push(("### 3.2", column, row, cell));
            }
        }
        let table = |heading: &str| -> (Vec<String>, BTreeMap<String, Vec<String>>) {
            let at = doc
                .find(&format!("\n{heading} "))
                .unwrap_or_else(|| panic!("keybinds.md lost {heading}"));
            let rows: Vec<Vec<String>> = doc[at..]
                .lines()
                .skip_while(|line| !line.starts_with('|'))
                .take_while(|line| line.starts_with('|'))
                .map(|line| {
                    line.trim()
                        .trim_matches('|')
                        .split('|')
                        .map(|cell| cell.trim().to_owned())
                        .collect()
                })
                .collect();
            let header = rows[0][1..].to_vec();
            let body = rows[2..]
                .iter()
                .map(|r| (r[0].clone(), r[1..].to_vec()))
                .collect();
            (header, body)
        };
        let mut wrong = Vec::new();
        for (heading, column, row, cell) in &want {
            let (header, body) = table(heading);
            let col = header
                .iter()
                .position(|h| h == column)
                .unwrap_or_else(|| panic!("{heading}: no column {column:?} in {header:?}"));
            let Some(doc_cell) = body.get(*row).map(|cells| &cells[col]) else {
                wrong.push(format!(
                    "{heading}: no {row:?} row (the SSOT does {cell:?} for {column})"
                ));
                continue;
            };
            if !(doc_cell == cell
                || doc_cell.starts_with(&format!("{cell} ("))
                || doc_cell.starts_with(&format!("{cell}, ")))
            {
                wrong.push(format!(
                    "{heading} {row} / {column}: doc says {doc_cell:?}, the SSOT does {cell:?}"
                ));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
    #[test]
    fn vendor_quirks_map_xpad_to_the_positional_layout() {
        let (g, _) = vendor_with(|_| {}).unwrap();
        let (names, map) = quirk_maps(&g.controller.quirks, Some("xpad"), 0x1234, 0x5678);
        assert_eq!(names, vec!["xpad"]);
        assert_eq!(
            map.get(&0x134),
            Some(&0x133),
            "physical Y (top) reports BTN_WEST -> BTN_NORTH"
        );
        assert_eq!(map.get(&0x133), Some(&0x134));
        assert_eq!(map.get(&0x2c0), Some(&0x222), "dpad_to_buttons left");
        assert_eq!(map.get(&0x2c3), Some(&0x221), "dpad_to_buttons down");
        assert_eq!(
            quirk_maps(&g.controller.quirks, None, 0x045e, 0x028e).0,
            vec!["xpad"],
            "matched by USB id (uinput fixture)"
        );
        assert!(
            quirk_maps(&g.controller.quirks, Some("playstation"), 0x054c, 0x0ce6)
                .1
                .is_empty(),
            "DualSense is positional: no fixup"
        );
        assert!(
            quirk_maps(&g.controller.quirks, None, 0x1209, 0x4d50)
                .1
                .is_empty(),
            "the agent pad is positional"
        );
        let (g, _) = vendor_with(|v| {
            controller(v)["quirks"]["xpad"]
                .as_table_mut()
                .unwrap()
                .insert("enabled".into(), false.into());
        })
        .unwrap();
        assert!(
            quirk_maps(&g.controller.quirks, Some("xpad"), 0x045e, 0x028e)
                .1
                .is_empty(),
            "enabled = false turns the vendor quirk off"
        );
    }
    #[test]
    fn pointer_velocity_curve_and_smoothing_require_valid_policy() {
        for (name, value) in [
            ("pointer_max_speed_px_s", -1.0),
            ("pointer_response_exponent", 0.5),
            ("pointer_smoothing_ms", -1.0),
        ] {
            assert!(
                vendor_with(|doc| {
                    controller(doc).insert(name.into(), toml::Value::Float(value));
                })
                .is_err(),
                "{name}"
            );
        }
    }
    #[test]
    fn quirks_stick_pseudo_keys_and_the_agent_pad_are_validated() {
        type Edit = Box<dyn FnOnce(&mut toml::Value)>;
        let set = |path: &'static [&'static str], val: toml::Value| -> Edit {
            Box::new(move |v: &mut toml::Value| {
                let mut t = controller(v);
                for k in &path[..path.len() - 1] {
                    t = t
                        .entry(k.to_string())
                        .or_insert_with(|| toml::Value::Table(Default::default()))
                        .as_table_mut()
                        .unwrap();
                }
                t.insert(path[path.len() - 1].into(), val);
            })
        };
        let remap = |pairs: &[(&str, &str)]| {
            toml::Value::Table(
                pairs
                    .iter()
                    .map(|(a, b)| (a.to_string(), toml::Value::from(*b)))
                    .collect(),
            )
        };
        let cases: Vec<(Edit, &str)> = vec![
            (
                set(
                    &["quirks", "xpad", "remap"],
                    remap(&[("BTN_NORTH", "BTN_WEST"), ("BTN_SOUTH", "BTN_WEST")]),
                ),
                "one-to-one",
            ),
            (
                set(
                    &["quirks", "xpad", "remap"],
                    remap(&[("0x400", "BTN_WEST")]),
                ),
                "outside the evdev button range",
            ),
            (
                set(
                    &["quirks", "xpad", "remap"],
                    remap(&[("LS_UP", "BTN_WEST")]),
                ),
                "stick direction",
            ),
            (
                set(
                    &["quirks", "xpad", "ids"],
                    toml::Value::Array(vec!["45e:28e".into()]),
                ),
                "vvvv:pppp",
            ),
            (
                set(
                    &["quirks", "bare", "remap"],
                    remap(&[("BTN_NORTH", "BTN_WEST"), ("BTN_WEST", "BTN_NORTH")]),
                ),
                "names no driver",
            ),
            (
                set(
                    &["quirks", "xpad", "remap"],
                    remap(&[("BTN_WEST", "BTN_NORTH")]),
                ),
                "a swap",
            ),
            (
                set(
                    &["mode_override_chord"],
                    toml::Value::Array(vec!["BTN_SELECT".into(), "RS_UP".into()]),
                ),
                "stick direction",
            ),
            (
                set(&["cursor_mode_button"], "LS_LEFT".into()),
                "stick direction",
            ),
            (
                set(&["room", "LS_UP"], "hypr:hypr3d:cancel".into()),
                "stick direction",
            ),
            (set(&["guide_button"], "LS_UP".into()), "stick direction"),
            (
                set(&["system_layer", "BTN_MODE"], "hypr:killactive".into()),
                "the layer's modifier",
            ),
            (
                set(&["system_layer", "LS_NOWHERE"], "hypr:killactive".into()),
                "unknown controller button",
            ),
            (set(&["agent_pad", "rate_hz"], 0.into()), "rate_hz"),
            (set(&["agent_pad", "ease"], "bounce".into()), "ease"),
            (set(&["agent_pad", "name"], "MiOS Agent Pad".into()), "{id}"),
            (
                set(&["agent_pad", "name"], "mios-vctl-agent-{id}".into()),
                "mios-vctl",
            ),
            (set(&["agent_pad", "min_ms"], 0.into()), "min_ms"),
            (
                set(&["agent_pad", "socket_dir"], "../escape".into()),
                "socket_dir",
            ),
            (set(&["agent_pad", "usb_id"], "zz:1".into()), "usb_id"),
            (set(&["agent_pad", "warp"], true.into()), "unknown field"),
        ];
        for (i, (edit, why)) in cases.into_iter().enumerate() {
            let e = vendor_with(edit)
                .err()
                .unwrap_or_else(|| panic!("case {i} accepted ({why})"));
            assert!(e.contains(why), "case {i}: {e}");
        }
        assert!(vendor_with(set(&["system_layer", "RS_UP"], "hypr:movewindow up".into())).is_ok());
        assert!(
            vendor_with(set(
                &["quirks", "x", "drivers"],
                toml::Value::Array(vec!["hid-nintendo".into()])
            ))
            .is_ok(),
            "a quirk without remap is inert, not an error"
        );
    }
    /// [keybindings.global.controller.osk]: the vendor table maps the d-pad and the four face buttons to the glass
    /// keyboard; an unknown button, an unknown control, an absolute or escaping socket path, a zero timeout or an unknown
    /// key refuses the policy.
    #[test]
    fn the_keyboard_routing_table_ships_the_dpad_and_refuses_bad_entries() {
        let (g, _) = vendor_with(|_| {}).unwrap();
        let osk = &g.controller.osk;
        assert!(osk.enabled);
        assert_eq!(osk.socket, "mios/osk.sock");
        let map = crate::osk::control_map(&osk.controls);
        use crate::osk::Control::*;
        for (code, c) in [
            (0x220, Up),
            (0x221, Down),
            (0x222, Left),
            (0x223, Right),
            (0x130, Activate),
            (0x131, Close),
        ] {
            assert_eq!(map.get(&code), Some(&c), "{code:#x}");
        }
        assert!(!map.contains_key(&0x13c), "Guide is never the keyboard's");
        assert_eq!(
            osk.ignore_keyboards,
            ["3346:1009"],
            "the NanoKVM Pro's emulated keyboard ([desktop.dock.osk])"
        );
        let set = |path: &'static [&'static str], value: toml::Value| {
            move |v: &mut toml::Value| {
                let mut t = controller(v);
                for k in &path[..path.len() - 1] {
                    t = t
                        .entry(*k)
                        .or_insert_with(|| toml::Value::Table(Default::default()))
                        .as_table_mut()
                        .unwrap();
                }
                t.insert(path[path.len() - 1].into(), value);
            }
        };
        type Edit = Box<dyn FnOnce(&mut toml::Value)>;
        let cases: Vec<(Edit, &str)> = vec![
            (
                Box::new(set(&["osk", "controls", "BTN_FOO"], "up".into())),
                "unknown button",
            ),
            (
                Box::new(set(&["osk", "controls", "BTN_SOUTH"], "click".into())),
                "one of up",
            ),
            (
                Box::new(set(&["osk", "socket"], "/run/x.sock".into())),
                "relative path",
            ),
            (
                Box::new(set(&["osk", "socket"], "../x.sock".into())),
                "relative path",
            ),
            (
                Box::new(set(&["osk", "request_timeout_ms"], 0.into())),
                "request_timeout_ms",
            ),
            (
                Box::new(set(&["osk", "ignore_keyboards"], vec!["3346:1009"].into())),
                "unknown field",
            ),
            (
                Box::new(|v: &mut toml::Value| {
                    v["desktop"]["dock"]["osk"]
                        .as_table_mut()
                        .unwrap()
                        .insert("ignore_keyboards".into(), vec!["3346-1009"].into());
                }),
                "USB id",
            ),
            (
                Box::new(set(&["osk", "grab"], true.into())),
                "unknown field",
            ),
        ];
        for (i, (edit, why)) in cases.into_iter().enumerate() {
            let e = vendor_with(edit)
                .err()
                .unwrap_or_else(|| panic!("case {i} accepted ({why})"));
            assert!(e.contains(why), "case {i}: {e}");
        }
    }
    /// [keybindings.global.controller.teleport]: teleport ships off with the documented source order, and a source
    /// name the daemon does not know, an empty list, a repeated source or an unknown key refuses the whole policy (as
    /// any config error does) instead of silently naming every pad by a fallback.
    #[test]
    fn the_teleport_table_ships_off_and_refuses_unknown_identity_sources() {
        let vendor = serde_json::to_value(vendor_with(|_| {}).unwrap().0.controller).unwrap();
        assert_eq!(vendor["teleport"]["enabled"], serde_json::json!(false));
        assert_eq!(
            vendor["teleport"]["identity_sources"],
            serde_json::json!(["usb_serial", "uniq", "phys"])
        );
        let sources = |names: &[&str]| -> Box<dyn FnOnce(&mut toml::Value)> {
            let names: Vec<toml::Value> = names.iter().map(|n| (*n).into()).collect();
            Box::new(move |v: &mut toml::Value| {
                controller(v)
                    .entry("teleport")
                    .or_insert_with(|| toml::Value::Table(Default::default()))
                    .as_table_mut()
                    .unwrap()
                    .insert("identity_sources".into(), toml::Value::Array(names));
            })
        };
        assert!(vendor_with(sources(&["uniq", "usb_serial"])).is_ok());
        for (edit, why) in [
            (sources(&["usb_serial", "serial"]), "serial"),
            (sources(&[]), "one or more distinct sources"),
            (sources(&["uniq", "uniq"]), "one or more distinct sources"),
        ] {
            let e = vendor_with(edit)
                .err()
                .unwrap_or_else(|| panic!("accepted ({why})"));
            assert!(e.contains(why), "{e}");
        }
        let e = vendor_with(|v| {
            controller(v)
                .entry("teleport")
                .or_insert_with(|| toml::Value::Table(Default::default()))
                .as_table_mut()
                .unwrap()
                .insert("relay".into(), true.into());
        })
        .err()
        .unwrap_or_else(|| panic!("an unknown teleport key was accepted"));
        assert!(e.contains("unknown field"), "{e}");
    }
    /// [keybindings.global.controller].clone_ff_effects_max: rumble passthrough ships on with 16 effects, a tier may
    /// turn it off with 0, and more than the kernel's FF_MAX_EFFECTS (96) refuses the policy.
    #[test]
    fn clone_ff_effects_max_ships_at_16_and_is_bounded_by_the_kernel() {
        let vendor = serde_json::to_value(vendor_with(|_| {}).unwrap().0.controller).unwrap();
        assert_eq!(vendor["clone_ff_effects_max"], serde_json::json!(16));
        let set = |n: i64| {
            move |v: &mut toml::Value| {
                controller(v).insert("clone_ff_effects_max".into(), n.into());
            }
        };
        for ok in [0, 1, 96] {
            assert!(vendor_with(set(ok)).is_ok(), "{ok}");
        }
        let e = vendor_with(set(97))
            .err()
            .unwrap_or_else(|| panic!("97 effects accepted"));
        assert!(e.contains("clone_ff_effects_max"), "{e}");
        assert!(vendor_with(set(-1)).is_err());
    }
    /// The mios-gate keybinds audit bounds clone_ff_effects_max by the same FF_MAX_EFFECTS the daemon does.
    #[test]
    fn the_gate_bounds_clone_ff_effects_max_like_the_daemon() {
        let gate = include_str!("../../../../src/mios-rs/mios-gate/src/keybinds.rs");
        assert!(
            gate.lines()
                .any(|l| l == format!("const FF_MAX_EFFECTS: i64 = {FF_MAX_EFFECTS};")),
            "mios-gate keybinds.rs must declare const FF_MAX_EFFECTS: i64 = {FF_MAX_EFFECTS};"
        );
    }
    /// The mios-gate keybinds audit refuses exactly the identity sources the daemon refuses: its IDENTITY_SOURCES list
    /// is the daemon's IdentitySource names, in order.
    #[test]
    fn the_gate_names_the_same_identity_sources_as_the_daemon() {
        let gate = include_str!("../../../../src/mios-rs/mios-gate/src/keybinds.rs");
        let line = gate
            .lines()
            .find(|l| l.starts_with("const IDENTITY_SOURCES: &[&str] = &["))
            .expect("mios-gate keybinds.rs declares IDENTITY_SOURCES");
        let names: Vec<String> = IdentitySource::ALL
            .iter()
            .map(|s| format!("{:?}", s.name()))
            .collect();
        assert_eq!(
            line,
            format!("const IDENTITY_SOURCES: &[&str] = &[{}];", names.join(", "))
        );
    }
    #[test]
    fn legacy_controller_buttons_refuse_stick_pseudo_keys() {
        // D1: the resolver takes LS_*/RS_* as system-layer keys only. The legacy Hypr3D roles (the held L3+R3
        // toggle/release chord, the North capture, grab/resize, view/jump/crouch, ShaderGlass) need real buttons.
        let mut fields: Vec<(String, toml::Value)> = vec![(
            "toggle_chord".into(),
            toml::Value::Array(vec!["LS_UP".into(), "BTN_THUMBR".into()]),
        )];
        for f in [
            "grab_button",
            "resize_button",
            "view_mode_button",
            "jump_button",
            "crouch_button",
            "fullscreen_button",
            "shaderglass_toggle_button",
            "shaderglass_cycle_button",
        ] {
            fields.push((f.into(), "RS_DOWN".into()));
        }
        for (field, val) in fields {
            let f2 = field.clone();
            let e = vendor_with(move |v| {
                v["desktop"]["hyprland"]["hypr3d"]["controller"]
                    .as_table_mut()
                    .unwrap()
                    .insert(f2, val);
            })
            .err()
            .unwrap_or_else(|| panic!("{field} accepted a stick pseudo-key"));
            assert!(
                e.contains(&format!("controller.{field}")) && e.contains("stick direction"),
                "{field}: {e}"
            );
        }
        assert!(
            vendor_with(|_| {}).is_ok(),
            "the vendor SSOT uses real buttons"
        );
    }
    #[test]
    fn a_device_quirk_map_never_routes_two_buttons_as_one() {
        let xpad_keys: Vec<u16> = (0x130..=0x13e)
            .filter(|c| ![0x132, 0x135, 0x138, 0x139].contains(c))
            .collect();
        let swap: BTreeMap<u16, u16> = [(0x134, 0x133), (0x133, 0x134), (0x2c0, 0x222)]
            .into_iter()
            .collect();
        assert_eq!(
            quirk_collision(&xpad_keys, &swap),
            None,
            "a swap keeps every button distinct; an unreported source is inert"
        );
        let partial: BTreeMap<u16, u16> = [(0x134, 0x133)].into_iter().collect();
        assert_eq!(
            quirk_collision(&xpad_keys, &partial),
            Some((0x133, 0x134, 0x133)),
            "West -> North alone: two Norths"
        );
        let mut dpad = xpad_keys.clone();
        dpad.extend([0x2c0, 0x222]);
        let into_dpad: BTreeMap<u16, u16> = [(0x2c0, 0x222)].into_iter().collect();
        assert!(
            quirk_collision(&dpad, &into_dpad).is_some(),
            "a target the device also reports natively collides"
        );
    }
    #[test]
    fn stick_pseudo_keys_are_never_real_codes() {
        for n in [
            "LS_UP", "LS_DOWN", "LS_LEFT", "LS_RIGHT", "RS_UP", "RS_DOWN", "RS_LEFT", "RS_RIGHT",
        ] {
            let c = system_layer_code(n).unwrap();
            assert!(
                c > 0x2ff && mios_resolver::keybindings::is_stick_pseudo(c),
                "{n}"
            );
            assert!(
                button_code(n).unwrap_err().contains("stick direction"),
                "{n}: only the system layer takes it"
            );
        }
        assert!(
            normalize_chord("BTN_SOUTH+LS_UP", " ").is_err(),
            "a chord takes buttons only"
        );
    }
    #[test]
    fn vendor_room_table_is_declared_and_valid() {
        let v: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let (g, _) = GlobalConfig::from_value(&v).unwrap();
        let room = &g.controller.room;
        assert_eq!(
            room.get("BTN_EAST"),
            Some(&RoomAction::Press("hypr:hypr3d:cancel".into()))
        );
        assert_eq!(
            room.get("BTN_THUMBL"),
            Some(&RoomAction::Press("hypr:hypr3d:sprint".into()))
        );
        assert_eq!(
            room.get("BTN_THUMBR"),
            Some(&RoomAction::Press("hypr:hypr3d:recenter".into()))
        );
        assert_eq!(
            room.get("BTN_SELECT"),
            Some(&RoomAction::TapHold(vec![
                "hypr:hypr3d:view".into(),
                "quickshell:keymap-toggle".into()
            ]))
        );
        assert_eq!(
            room.get("BTN_MODE"),
            Some(&RoomAction::Press("quickshell:drawer-toggle".into()))
        );
    }
    #[test]
    fn room_table_rejects_what_the_dispatcher_cannot_run_and_the_contract_buttons() {
        assert!(
            vendor_with_room("BTN_EAST = \"none\"").is_ok(),
            "none is the unbind word"
        );
        for (bad, why) in [
            (
                "BTN_EAST = \"hypr:hypr3d:unknown\"",
                "unsupported room action unknown",
            ),
            ("BTN_EAST = \"\"", "action needs namespace"),
            ("BTN_EAST = \"bogus\"", "action needs namespace"),
            ("BTN_NOPE = \"hypr:hypr3d:cancel\"", ""),
            ("BTN_EAST = [\"hypr:hypr3d:cancel\"]", "exactly two"),
            (
                "BTN_MODE = [\"quickshell:drawer-toggle\", \"quickshell:keymap-toggle\"]",
                "Guide is a tap",
            ),
            (
                "BTN_THUMBL = [\"hypr:hypr3d:sprint\", \"hypr:hypr3d:recenter\"]",
                "clean release",
            ),
            ("BTN_NORTH = \"hypr:hypr3d:cancel\"", "ownership contract"),
        ] {
            let e = vendor_with_room(bad)
                .err()
                .unwrap_or_else(|| panic!("accepted {bad}"));
            assert!(e.contains(why), "{bad}: {e}");
        }
    }
    #[test]
    fn canonical_modifier_order() {
        assert_eq!(
            normalize_chord("shift+ctrl+Super+b", " ").unwrap(),
            "SUPER+CTRL+SHIFT+b"
        );
    }
    #[test]
    fn modifier_alias() {
        assert_eq!(
            normalize_chord("SUPER_CTRL+Space", " ").unwrap(),
            "SUPER+CTRL+space"
        );
    }
    #[test]
    fn multiple_steps() {
        assert_eq!(
            normalize_chord("ctrl+x ctrl+Return", " ").unwrap(),
            "CTRL+x CTRL+return"
        );
    }
    #[test]
    fn button_names_keep_underscores() {
        assert_eq!(
            normalize_chord("BTN_TL+BTN_MODE", " ").unwrap(),
            "BTN_MODE+BTN_TL"
        );
    }
    #[test]
    fn button_aliases_are_identical() {
        assert_eq!(
            normalize_chord("BTN_A", " ").unwrap(),
            normalize_chord("BTN_SOUTH", " ").unwrap()
        );
    }
    #[test]
    fn malformed_chords_fail() {
        for c in ["", "CTRL", "CTRL+CTRL+a", "SUPER++b", "a+b", "BTN_BAD"] {
            assert!(normalize_chord(c, " ").is_err(), "{c}");
        }
    }
    #[test]
    fn context_priority_and_anchoring() {
        let (c, _) = fixture();
        assert_eq!(c.classify("steam_app_123", true), "desktop-3d");
        assert_eq!(
            c.classify_window(Some("steam_app_123"), true, true),
            "app-capture"
        );
        assert_eq!(c.classify("looking-glass-client", true), "desktop-3d");
        assert_eq!(c.classify("Alacritty", false), "terminal");
        assert_eq!(c.classify("not-Alacritty", false), "desktop-2d");
    }
    #[test]
    fn captured_navigation_contexts_require_configured_window_or_console_profiles() {
        for contexts in [
            vec![],
            vec!["terminal"],
            vec!["console"],
            vec!["terminal", "console"],
            vec!["desktop-2d", "terminal", "game", "vm-passthrough"],
        ] {
            let (cfg, _) = fixture_nav_with(|value| {
                value["keybindings"]["global"]["controller"]["capture_navigation_contexts"] =
                    toml::Value::try_from(&contexts).unwrap();
            });
            assert_eq!(cfg.controller.capture_navigation_contexts, contexts);
        }
        let (missing, _) = fixture_nav_with(|value| {
            value["keybindings"]["global"]["controller"]
                .as_table_mut()
                .unwrap()
                .remove("capture_navigation_contexts");
        });
        assert!(missing.controller.capture_navigation_contexts.is_empty());
        for contexts in [
            vec!["app-capture"],
            vec!["desktop-3d"],
            vec!["controller"],
            vec!["invented"],
            vec!["terminal", "terminal"],
            vec!["console", "console"],
        ] {
            let error = try_fixture_nav_with(|value| {
                value["keybindings"]["global"]["controller"]["capture_navigation_contexts"] =
                    toml::Value::try_from(&contexts).unwrap();
            })
            .expect_err("invalid captured navigation contexts accepted");
            assert!(error.contains("capture_navigation_contexts"), "{error}");
        }
        assert!(try_fixture_nav_with(|value| {
            value["keybindings"]["global"]["controller"]["capture_navigation_contexts"] =
                toml::Value::Array(vec![toml::Value::Integer(7)]);
        })
        .is_err());
        for context in ["terminal", "console"] {
            let result = try_fixture_nav_with(|value| {
                value["keybindings"]["global"]["controller"]["capture_navigation_contexts"] =
                    toml::Value::try_from(vec![context]).unwrap();
                value["keybindings"]["global"]["controller"]["nav"]["contexts"]
                    .as_table_mut()
                    .unwrap()
                    .remove(context);
            });
            assert!(result.is_err(), "unconfigured captured context {context}");
        }
    }
    #[test]
    fn controller_cursor_shape_requires_an_explicit_virtual_pointer() {
        let (defaults, _) = fixture_nav_with(|value| {
            let table = value["keybindings"]["global"]["controller"]
                .as_table_mut()
                .unwrap();
            table.remove("cursor_shape");
            table.remove("virtual_pointer");
        });
        assert!(
            defaults.controller.cursor_shape.is_empty()
                && defaults.controller.virtual_pointer.is_empty()
        );
        for shape in ["", "crosshair", "left_ptr", "reticle-large"] {
            let (cfg, _) = fixture_nav_with(|value| {
                let table = value["keybindings"]["global"]["controller"]
                    .as_table_mut()
                    .unwrap();
                table.insert("cursor_shape".into(), shape.into());
                table.insert("virtual_pointer".into(), "mios-vctl-pointer".into());
            });
            assert_eq!(cfg.controller.cursor_shape, shape);
            assert_eq!(cfg.controller.virtual_pointer, "mios-vctl-pointer");
        }
        for (shape, device) in [
            ("crosshair", ""),
            ("../crosshair", "mios-vctl-pointer"),
            ("crosshair;exec", "mios-vctl-pointer"),
            ("crosshair\n", "mios-vctl-pointer"),
            ("crosshair", "mios-vctl-pointer\n"),
        ] {
            assert!(
                try_fixture_nav_with(|value| {
                    let table = value["keybindings"]["global"]["controller"]
                        .as_table_mut()
                        .unwrap();
                    table.insert("cursor_shape".into(), shape.into());
                    table.insert("virtual_pointer".into(), device.into());
                })
                .is_err(),
                "{shape:?} / {device:?}"
            );
        }
    }
    fn binding(id: &str, chord: &str) -> Binding {
        Binding {
            always_active: false,
            id: id.into(),
            tier: 1,
            chord: chord.into(),
            action: "mios:launcher".into(),
            bypass: None,
            contexts: vec!["desktop-2d".into()],
            passthrough: vec![],
            scope: "host".into(),
            note: String::new(),
        }
    }
    #[test]
    fn collisions_fail() {
        let (mut c, _) = fixture();
        c.bindings = vec![
            binding("one", "CTRL+SUPER+b"),
            binding("two", "SUPER+CTRL+b"),
        ];
        assert!(c.validate().unwrap_err().contains("collision"));
    }
    #[test]
    fn prefix_collision_fails() {
        let (mut c, _) = fixture();
        c.bindings = vec![binding("one", "CTRL+x"), binding("two", "CTRL+x CTRL+b")];
        assert!(c.validate().is_err());
    }
    #[test]
    fn distinct_contexts_do_not_collide() {
        let (mut c, _) = fixture();
        let a = binding("one", "SUPER+b");
        let mut b = binding("two", "SUPER+b");
        b.contexts = vec!["desktop-3d".into()];
        c.bindings = vec![a, b];
        c.validate().unwrap();
    }
    #[test]
    fn terminal_defaults_owned_by_app() {
        let (mut c, _) = fixture();
        let mut b = binding("bad", "CTRL+b");
        b.contexts = vec!["terminal".into()];
        c.bindings = vec![b];
        assert!(c.validate().unwrap_err().contains("terminal owns"));
    }
    #[test]
    fn invalid_regex_and_nan_rejected() {
        let (mut c, _) = fixture();
        c.contexts.insert("terminal".into(), vec!["[".into()]);
        assert!(c.validate().is_err());
        let (mut c, _) = fixture();
        c.controller.stick_deadzone = f64::NAN;
        assert!(c.validate().is_err());
    }
}

#[cfg(test)]
mod shared_conformance {
    use super::*;
    #[test]
    fn gate_and_daemon_share_chord_vectors() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join("usr/share/mios/keybinds/chord-vectors.json"))
            .expect("shared chord vectors must ship with the source");
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        let cases = v["cases"].as_array().unwrap();
        assert!(cases.len() >= 12);
        for case in cases {
            let chord = case["input"].as_str().unwrap();
            let actual = normalize_chord(chord, " ");
            if let Some(expected) = case.get("expect").and_then(|v| v.as_array()) {
                let expected = expected
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join(" ");
                assert_eq!(actual.unwrap(), expected, "{chord}");
            } else {
                assert!(actual.is_err(), "must reject: {chord}");
            }
        }
    }
}

#[cfg(test)]
mod action_tests {
    use super::*;
    #[test]
    fn quotes_are_argv_not_shell() {
        assert_eq!(
            command_argv("terminal --title 'Two words' -e /bin/true").unwrap(),
            vec!["terminal", "--title", "Two words", "-e", "/bin/true"]
        );
    }
    #[test]
    fn malformed_and_shell_pipelines_are_rejected() {
        for c in ["", "tool 'unterminated", "tool | other", "tool && other"] {
            assert!(command_argv(c).is_err(), "{c}");
        }
    }
    #[test]
    fn desktop_terminal_and_monitor_are_resolved_from_existing_registry() {
        let (c, _) = super::tests::fixture();
        assert!(c.resolved_actions["exec:mios-terminal"]
            .iter()
            .any(|s| s == "-e"));
        assert!(c.resolved_actions["mios:system-monitor"]
            .iter()
            .any(|s| s == "system"));
        assert!(
            !c.resolved_actions.contains_key("quickshell:monitor-toggle"),
            "C-19: the old alias is gone"
        );
        assert_eq!(c.resolved_actions["quickshell:lock"], vec!["hyprlock"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unresolved_app_verbs_are_disabled_before_startup_and_reload() {
        for action in ["quickshell:drawer-togle", "hypr:movefocu left"] {
            let (cfg, _) = crate::config::tests::try_fixture_mon_with(|v| {
                v["keybindings"]["global"]["controller"]["nav"]["mon_tmux"]
                    .as_table_mut()
                    .unwrap()
                    .insert("BTN_MODE".into(), action.into());
            })
            .unwrap();
            let nav = &cfg.controller.nav;
            assert!(nav.apps.is_empty(), "{action} remained active");
            assert!(nav.app_error.as_deref().unwrap().contains(action));
            assert!(!nav.profiles.contains_key("mon_tmux"));
            assert!(nav.profiles.contains_key("terminal_tmux"));
            assert!(
                crate::runtime::unsupported_actions(&cfg).is_empty(),
                "an app-only verb must not stop the physical bridge"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn app_budget_failure_removes_every_app_only_action() {
        let (cfg, _) = crate::config::tests::try_fixture_mon_with(|v| {
            let nav = &mut v["keybindings"]["global"]["controller"]["nav"];
            nav["app_poll_ms"] = 900.into();
            nav["mon_tmux"]
                .as_table_mut()
                .unwrap()
                .insert("BTN_MODE".into(), "quickshell:drawer-togle".into());
        })
        .unwrap();
        let nav = &cfg.controller.nav;
        assert!(nav
            .app_error
            .as_deref()
            .unwrap()
            .contains("context_stale_ms"));
        assert!(nav.apps.is_empty());
        assert!(!nav.profiles.contains_key("mon_tmux"));
        assert!(nav.profiles.contains_key("terminal_tmux"));
        assert!(crate::runtime::unsupported_actions(&cfg).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unresolved_shared_base_verbs_remain_a_startup_failure() {
        let (cfg, _) = crate::config::tests::try_fixture_mon_with(|v| {
            v["keybindings"]["global"]["controller"]["nav"]["terminal_tmux"]["BTN_MODE"] =
                "quickshell:drawer-togle".into();
        })
        .unwrap();
        assert!(
            crate::runtime::unsupported_actions(&cfg)
                .contains(&"quickshell:drawer-togle".to_owned()),
            "a base action must never be silently discarded as an app-only failure"
        );
    }
}
