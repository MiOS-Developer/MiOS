// AI-hint: A controller's physical touchpad and motion node are broker-owned; real touch contacts are mirrored to a
//          virtual touchpad, with Guide-held extra fingers for the desktop's 3- and 4-finger gestures.
// AI-related: tools/native/mios-inputd/src/runtime.rs, tools/native/mios-inputd/src/linux.rs (TouchpadNode,
//             VirtualDevice::touchpad), usr/share/mios/mios.toml [keybindings.global.controller.touchpad],
//             usr/lib/udev/rules.d/70-mios-input.rules
//! The broker reads the physical touchpad while it owns the desktop seat and mirrors real contacts to a virtual
//! touchpad (`mios-vctl-touchpad-<eventN>`), so libinput and other desktop consumers see one source. Guide-held new
//! contacts may add `extra_fingers` for 3/4-finger gestures. Releasing the seat lifts projected contacts and releases
//! physical input nodes; the DualSense motion node stays grabbed alongside its sibling pad and touchpad.
use crate::router::Event;
use std::collections::BTreeMap;
use std::path::Path;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const SYN_DROPPED: u16 = 3;
pub const BTN_LEFT: u16 = 0x110;
const BTN_TOOL_PEN: u16 = 0x140;
pub const BTN_TOOL_FINGER: u16 = 0x145;
pub const BTN_TOOL_QUINTTAP: u16 = 0x148;
pub const BTN_TOUCH: u16 = 0x14a;
pub const BTN_TOOL_DOUBLETAP: u16 = 0x14d;
pub const BTN_TOOL_TRIPLETAP: u16 = 0x14e;
pub const BTN_TOOL_QUADTAP: u16 = 0x14f;
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;
pub const INPUT_PROP_POINTER: u16 = 0;
const INPUT_PROP_DIRECT: u16 = 1;
pub const INPUT_PROP_BUTTONPAD: u16 = 2;
/// The virtual touchpad's slots. libinput counts fingers from its slots, and five is the most a tool names.
pub const SLOTS: usize = 5;
/// Every key the virtual touchpad reports.
pub const KEYS: [u16; 7] = [
    BTN_LEFT,
    BTN_TOOL_FINGER,
    BTN_TOOL_QUINTTAP,
    BTN_TOUCH,
    BTN_TOOL_DOUBLETAP,
    BTN_TOOL_TRIPLETAP,
    BTN_TOOL_QUADTAP,
];
/// The tool key that tells libinput how many fingers are down (None: none).
pub fn tool_for(fingers: usize) -> Option<u16> {
    match fingers {
        0 => None,
        1 => Some(BTN_TOOL_FINGER),
        2 => Some(BTN_TOOL_DOUBLETAP),
        3 => Some(BTN_TOOL_TRIPLETAP),
        4 => Some(BTN_TOOL_QUADTAP),
        _ => Some(BTN_TOOL_QUINTTAP),
    }
}

/// An indirect multitouch surface with a finger tool: what udev and libinput call a touchpad. A touchscreen sets
/// INPUT_PROP_DIRECT and a tablet reports a pen.
pub fn is_touchpad(keys: &[u16], abs: &[u16], props: &[u16]) -> bool {
    keys.contains(&BTN_TOOL_FINGER)
        && keys.contains(&BTN_TOUCH)
        && !keys.contains(&BTN_TOOL_PEN)
        && abs.contains(&ABS_MT_POSITION_X)
        && abs.contains(&ABS_MT_POSITION_Y)
        && !props.contains(&INPUT_PROP_DIRECT)
}

/// The touchpad node (`eventM`) of the controller whose pad node is `event` (`eventN`): another input device under the
/// same parent device. hid-playstation and hid-sony register the gamepad, its touchpad and its motion sensors there.
/// `sys` is the sysfs root ("/sys"). None: the pad has no touchpad.
pub fn sibling_touchpad(sys: &Path, event: &str) -> Option<String> {
    // /sys/class/input/eventN -> <parent>/input/inputK/eventN: the parent's input/ holds every input device it made.
    let node = std::fs::canonicalize(sys.join("class/input").join(event)).ok()?;
    let inputs = node.parent()?.parent()?;
    let mut found = vec![];
    for entry in std::fs::read_dir(inputs).ok()?.flatten() {
        let dir = entry.path();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        let keys = crate::linux::sysfs_mask_bits(&read("capabilities/key"));
        let abs = crate::linux::sysfs_mask_bits(&read("capabilities/abs"));
        let props = crate::linux::sysfs_mask_bits(&read("properties"));
        if !is_touchpad(&keys, &abs, &props) {
            continue;
        }
        for sub in std::fs::read_dir(&dir).ok()?.flatten() {
            let name = sub.file_name().to_string_lossy().into_owned();
            if name.starts_with("event") && name != event {
                found.push(name);
            }
        }
    }
    found.sort();
    found.into_iter().next()
}

/// The motion-sensor event node registered beside a controller pad by hid-playstation/hid-sony, if present.
pub fn sibling_motion_sensor(sys: &Path, event: &str) -> Option<String> {
    let node = std::fs::canonicalize(sys.join("class/input").join(event)).ok()?;
    let inputs = node.parent()?.parent()?;
    let mut found = vec![];
    for entry in std::fs::read_dir(inputs).ok()?.flatten() {
        let dir = entry.path();
        let name = std::fs::read_to_string(dir.join("name")).unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        if !lower.contains("motion") || !lower.contains("sensor") {
            continue;
        }
        for sub in std::fs::read_dir(&dir).ok()?.flatten() {
            let name = sub.file_name().to_string_lossy().into_owned();
            if name.starts_with("event") && name != event {
                found.push(name);
            }
        }
    }
    found.sort();
    found.into_iter().next()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    x: i32,
    y: i32,
}

/// The source touchpad's touches and the last frame emitted to its virtual mirror.
pub struct Mirror {
    extra: usize,
    guide: bool,
    guide_anchor: Option<usize>,
    spacing: i32,
    x: (i32, i32),
    /// Source: the current slot, and per slot the touch (its source tracking id is not needed) that began here.
    slot: usize,
    src: Vec<Option<Point>>,
    button: bool,
    /// Source slot -> output slot, kept for the touch's life so libinput never sees a finger jump slots.
    real: BTreeMap<usize, usize>,
    /// Output: what was last emitted per slot (tracking id, position).
    out: [Option<(i32, Point)>; SLOTS],
    out_button: bool,
    out_tool: Option<u16>,
    out_xy: Option<Point>,
    side: i32,
    next_id: i32,
    began: bool,
}
impl Mirror {
    /// `extra` fingers follow the first one, `spacing` device units apart; `x` is the touchpad's X range;
    /// `source_slots` how many touches the source tracks.
    pub fn new(extra: usize, spacing: i32, x: (i32, i32), source_slots: usize) -> Self {
        Self {
            extra: extra.min(SLOTS - 1),
            // Keep the standalone mirror's historical constructor behavior. The live bridge turns Guide extras off
            // initially and enables them only for new touches while Guide is held.
            guide: true,
            guide_anchor: None,
            spacing: spacing.max(1),
            x,
            slot: 0,
            src: vec![None; source_slots.clamp(1, SLOTS)],
            button: false,
            real: BTreeMap::new(),
            out: [None; SLOTS],
            out_button: false,
            out_tool: None,
            out_xy: None,
            side: 1,
            next_id: 0,
            began: false,
        }
    }
    /// One source event. Returns the frame to write to the virtual touchpad at each SYN_REPORT (empty otherwise).
    pub fn feed(&mut self, e: Event) -> Vec<Event> {
        match (e.kind, e.code) {
            (EV_ABS, ABS_MT_SLOT) => self.slot = usize::try_from(e.value).unwrap_or(usize::MAX),
            (EV_ABS, ABS_MT_TRACKING_ID) => {
                let slot = self.slot;
                let mut began = false;
                if let Some(touch) = self.src.get_mut(slot) {
                    if e.value >= 0 {
                        // The position events of the same frame follow; until then it sits where the slot last was.
                        *touch = Some(touch.unwrap_or(Point { x: self.x.0, y: 0 }));
                        self.began = true;
                        began = true;
                    } else {
                        *touch = None;
                    }
                }
                if began && self.guide && self.guide_anchor.is_none() {
                    self.guide_anchor = Some(slot);
                } else if e.value < 0 && self.guide_anchor == Some(slot) {
                    self.guide_anchor = None;
                }
            }
            (EV_ABS, ABS_MT_POSITION_X) => {
                if let Some(Some(p)) = self.src.get_mut(self.slot) {
                    p.x = e.value;
                }
            }
            (EV_ABS, ABS_MT_POSITION_Y) => {
                if let Some(Some(p)) = self.src.get_mut(self.slot) {
                    p.y = e.value;
                }
            }
            (EV_KEY, BTN_LEFT) => self.button = e.value != 0,
            (EV_SYN, SYN_DROPPED) => {
                self.src.iter_mut().for_each(|t| *t = None);
                self.guide_anchor = None;
            }
            (EV_SYN, SYN_REPORT) => return self.frame(),
            _ => {}
        }
        vec![]
    }
    /// Enable extra fingers for new touches that begin while Guide is held. Existing touches remain mirrored once.
    pub fn set_guide(&mut self, guide: bool) -> Vec<Event> {
        if self.guide == guide {
            return vec![];
        }
        self.guide = guide;
        self.guide_anchor = None;
        self.frame()
    }
    /// Guide was released (or the mirror stops): every mirrored finger lifts and the click is let go.
    pub fn lift(&mut self) -> Vec<Event> {
        self.src.iter_mut().for_each(|t| *t = None);
        self.guide_anchor = None;
        self.button = false;
        self.slot = 0;
        self.frame()
    }
    /// A finger landed since the last call: the held Guide is being used for a gesture.
    pub fn take_began(&mut self) -> bool {
        std::mem::take(&mut self.began)
    }
    fn frame(&mut self) -> Vec<Event> {
        // Real touches keep their output slot; a new one takes the lowest free slot below the extra fingers' slots.
        let extra = if self.guide && self.guide_anchor.is_some() {
            self.extra
        } else {
            0
        };
        let real_slots = SLOTS - extra;
        self.real
            .retain(|src, _| self.src.get(*src).is_some_and(Option::is_some));
        for (src, touch) in self.src.iter().enumerate() {
            if touch.is_some() && !self.real.contains_key(&src) {
                if let Some(free) = (0..real_slots).find(|o| !self.real.values().any(|v| v == o)) {
                    self.real.insert(src, free);
                }
            }
        }
        let mut want: [Option<Point>; SLOTS] = [None; SLOTS];
        for (src, out) in &self.real {
            want[*out] = self.src[*src];
        }
        // The extra fingers follow the real finger in the lowest slot, on the side with room, `spacing` apart.
        let anchor = self
            .guide_anchor
            .and_then(|src| self.real.get(&src).and_then(|out| want.get(*out)).copied().flatten());
        if let Some(a) = anchor {
            let had_extra = (real_slots..SLOTS).any(|o| self.out[o].is_some());
            if !had_extra {
                self.side = if a.x <= (self.x.0 + self.x.1) / 2 {
                    1
                } else {
                    -1
                };
            }
            for k in 1..=extra {
                let x = a.x + self.side * k as i32 * self.spacing;
                want[SLOTS - k] = Some(Point {
                    x: x.clamp(self.x.0, self.x.1),
                    y: a.y,
                });
            }
        }
        let mut events = vec![];
        let mut slot: Option<usize> = None;
        let mut select = |events: &mut Vec<Event>, i: usize| {
            if slot != Some(i) {
                events.push(Event::new(EV_ABS, ABS_MT_SLOT, i as i32));
                slot = Some(i);
            }
        };
        for (i, next) in want.iter().enumerate() {
            match (self.out[i], next) {
                (None, Some(p)) => {
                    select(&mut events, i);
                    let id = self.next_id;
                    self.next_id = (self.next_id + 1) % 65536;
                    events.push(Event::new(EV_ABS, ABS_MT_TRACKING_ID, id));
                    events.push(Event::new(EV_ABS, ABS_MT_POSITION_X, p.x));
                    events.push(Event::new(EV_ABS, ABS_MT_POSITION_Y, p.y));
                    self.out[i] = Some((id, *p));
                }
                (Some((id, old)), Some(p)) => {
                    if old.x != p.x {
                        select(&mut events, i);
                        events.push(Event::new(EV_ABS, ABS_MT_POSITION_X, p.x));
                    }
                    if old.y != p.y {
                        select(&mut events, i);
                        events.push(Event::new(EV_ABS, ABS_MT_POSITION_Y, p.y));
                    }
                    self.out[i] = Some((id, *p));
                }
                (Some(_), None) => {
                    select(&mut events, i);
                    events.push(Event::new(EV_ABS, ABS_MT_TRACKING_ID, -1));
                    self.out[i] = None;
                }
                (None, None) => {}
            }
        }
        let fingers = self.out.iter().flatten().count();
        let tool = tool_for(fingers);
        if tool != self.out_tool {
            if let Some(old) = self.out_tool {
                events.push(Event::new(EV_KEY, old, 0));
            }
            if self.out_tool.is_none() != tool.is_none() {
                events.push(Event::new(EV_KEY, BTN_TOUCH, i32::from(tool.is_some())));
            }
            if let Some(new) = tool {
                events.push(Event::new(EV_KEY, new, 1));
            }
            self.out_tool = tool;
        }
        // The single-touch axes follow the first finger, as the kernel's own MT emulation does.
        let first = self.out[..real_slots]
            .iter()
            .flatten()
            .next()
            .map(|(_, p)| *p);
        if let Some(p) = first.filter(|p| Some(*p) != self.out_xy) {
            events.push(Event::new(EV_ABS, ABS_X, p.x));
            events.push(Event::new(EV_ABS, ABS_Y, p.y));
        }
        self.out_xy = first;
        if self.button != self.out_button {
            events.push(Event::new(EV_KEY, BTN_LEFT, i32::from(self.button)));
            self.out_button = self.button;
        }
        if !events.is_empty() {
            events.push(Event::new(EV_SYN, SYN_REPORT, 0));
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs(code: u16, value: i32) -> Event {
        Event::new(EV_ABS, code, value)
    }
    fn syn() -> Event {
        Event::new(EV_SYN, SYN_REPORT, 0)
    }
    fn run(m: &mut Mirror, events: &[Event]) -> Vec<Event> {
        events.iter().flat_map(|e| m.feed(*e)).collect()
    }
    /// The touches a frame sequence leaves active, by output slot, as the kernel's slot state would hold them.
    fn state(events: &[Event]) -> (BTreeMap<i32, (i32, i32)>, Option<u16>) {
        let (mut slot, mut slots, mut tool) = (0, BTreeMap::<i32, (i32, i32, i32)>::new(), None);
        for e in events {
            match (e.kind, e.code) {
                (EV_ABS, ABS_MT_SLOT) => slot = e.value,
                (EV_ABS, ABS_MT_TRACKING_ID) if e.value < 0 => {
                    slots.remove(&slot);
                }
                (EV_ABS, ABS_MT_TRACKING_ID) => {
                    slots.insert(slot, (e.value, 0, 0));
                }
                (EV_ABS, ABS_MT_POSITION_X) => slots.get_mut(&slot).unwrap().1 = e.value,
                (EV_ABS, ABS_MT_POSITION_Y) => slots.get_mut(&slot).unwrap().2 = e.value,
                (EV_KEY, code) if KEYS[1..].contains(&code) && code != BTN_TOUCH => {
                    if e.value == 1 {
                        tool = Some(code)
                    } else if tool == Some(code) {
                        tool = None
                    }
                }
                _ => {}
            }
        }
        (
            slots
                .into_iter()
                .map(|(s, (_, x, y))| (s, (x, y)))
                .collect(),
            tool,
        )
    }
    fn down(slot: i32, id: i32, x: i32, y: i32) -> [Event; 4] {
        [
            abs(ABS_MT_SLOT, slot),
            abs(ABS_MT_TRACKING_ID, id),
            abs(ABS_MT_POSITION_X, x),
            abs(ABS_MT_POSITION_Y, y),
        ]
    }

    #[test]
    fn one_finger_is_three_and_two_fingers_are_four_moving_together() {
        let mut m = Mirror::new(2, 100, (0, 1919), 2);
        let mut all = run(
            &mut m,
            &[down(0, 7, 400, 500).as_slice(), &[syn()]].concat(),
        );
        assert!(m.take_began(), "a landing finger marks Guide as used");
        let (slots, tool) = state(&all);
        assert_eq!(tool, Some(BTN_TOOL_TRIPLETAP), "{all:?}");
        assert_eq!(
            slots.values().copied().collect::<Vec<_>>(),
            [(400, 500), (600, 500), (500, 500)]
        );
        // The finger moves: every mirrored finger moves with it (a swipe, never a pinch).
        all.extend(run(
            &mut m,
            &[abs(ABS_MT_SLOT, 0), abs(ABS_MT_POSITION_Y, 300), syn()],
        ));
        let (slots, _) = state(&all);
        assert!(slots.values().all(|(_, y)| *y == 300), "{slots:?}");
        // A second real finger: four fingers.
        all.extend(run(
            &mut m,
            &[down(1, 8, 450, 320).as_slice(), &[syn()]].concat(),
        ));
        let (slots, tool) = state(&all);
        assert_eq!(tool, Some(BTN_TOOL_QUADTAP));
        assert_eq!(slots.len(), 4);
        assert!(m.take_began(), "the second finger landed too");
        // Guide released: everything lifts and the tool and BTN_TOUCH go up.
        let lift = m.lift();
        all.extend(lift.iter().copied());
        let (slots, tool) = state(&all);
        assert!(slots.is_empty() && tool.is_none(), "{lift:?}");
        assert_eq!(
            lift.iter()
                .filter(|e| e.kind == EV_KEY && e.code == BTN_TOUCH)
                .map(|e| e.value)
                .collect::<Vec<_>>(),
            [0]
        );
        assert_eq!(lift.last(), Some(&syn()));
        assert!(m.lift().is_empty(), "a second lift has nothing to say");
    }

    #[test]
    fn the_extra_fingers_go_to_the_side_with_room_and_stay_there() {
        let mut m = Mirror::new(2, 100, (0, 1919), 2);
        let all = run(
            &mut m,
            &[down(0, 1, 1900, 500).as_slice(), &[syn()]].concat(),
        );
        let (slots, _) = state(&all);
        assert_eq!(
            slots.values().map(|p| p.0).collect::<Vec<_>>(),
            [1900, 1700, 1800]
        );
        // Moving past the middle keeps the side chosen at landing, so the fingers never cross.
        let more = run(
            &mut m,
            &[abs(ABS_MT_SLOT, 0), abs(ABS_MT_POSITION_X, 300), syn()],
        );
        let (slots, _) = state(&[all, more].concat());
        assert_eq!(
            slots.values().map(|p| p.0).collect::<Vec<_>>(),
            [300, 100, 200]
        );
    }

    #[test]
    fn a_touch_already_down_is_not_mirrored_and_extra_zero_is_plain() {
        let mut m = Mirror::new(2, 100, (0, 1919), 2);
        // Positions for a slot whose touch began before the mirror: nothing to replay.
        assert!(run(
            &mut m,
            &[abs(ABS_MT_SLOT, 0), abs(ABS_MT_POSITION_X, 10), syn()]
        )
        .is_empty());
        assert!(!m.take_began());
        let mut plain = Mirror::new(0, 100, (0, 1919), 2);
        let all = run(
            &mut plain,
            &[down(0, 1, 10, 10).as_slice(), &[syn()]].concat(),
        );
        assert_eq!(
            state(&all),
            ([(0, (10, 10))].into_iter().collect(), Some(BTN_TOOL_FINGER))
        );
    }

    #[test]
    fn the_click_is_replayed_and_let_go_on_lift() {
        let mut m = Mirror::new(2, 100, (0, 1919), 2);
        let mut all = run(
            &mut m,
            &[
                down(0, 1, 10, 10).as_slice(),
                &[Event::new(EV_KEY, BTN_LEFT, 1), syn()],
            ]
            .concat(),
        );
        assert!(all.contains(&Event::new(EV_KEY, BTN_LEFT, 1)));
        all = m.lift();
        assert!(all.contains(&Event::new(EV_KEY, BTN_LEFT, 0)));
    }

    #[test]
    fn a_dualsense_finds_its_touchpad_and_nothing_else_does() {
        // hid-playstation's real layout: the gamepad, its touchpad and its motion sensors under one HID device.
        let root = std::env::temp_dir().join(format!("mios-touchpad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let hid = root.join("devices/pci0000:00/usb1/1-3/1-3:1.3/0003:054C:0CE6.0007/input");
        let class = root.join("class/input");
        std::fs::create_dir_all(&class).unwrap();
        let node = |input: &str, event: &str, key: &str, abs: &str, props: &str| {
            let dir = hid.join(input);
            std::fs::create_dir_all(dir.join(event)).unwrap();
            std::fs::create_dir_all(dir.join("capabilities")).unwrap();
            std::fs::write(dir.join("capabilities/key"), key).unwrap();
            std::fs::write(dir.join("capabilities/abs"), abs).unwrap();
            std::fs::write(dir.join("properties"), props).unwrap();
            std::os::unix::fs::symlink(dir.join(event), class.join(event)).unwrap();
        };
        node(
            "input13",
            "event13",
            "7fdb000000000000 0 0 0 0",
            "3003f",
            "0",
        );
        node(
            "input14",
            "event14",
            "2420 10000 0 0 0 0",
            "260800000000003",
            "5",
        );
        node("input15", "event15", "0", "3f", "40");
        assert_eq!(
            sibling_touchpad(&root, "event13").as_deref(),
            Some("event14")
        );
        // The touchpad itself, the motion sensors and an unknown node have no other touchpad.
        assert_eq!(sibling_touchpad(&root, "event14"), None);
        assert_eq!(sibling_touchpad(&root, "event99"), None);
        // A touchscreen (INPUT_PROP_DIRECT) is never a controller touchpad.
        std::fs::write(hid.join("input14/properties"), "2").unwrap();
        assert_eq!(sibling_touchpad(&root, "event13"), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}
