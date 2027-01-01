// AI-hint: Tests of the key-binding editor's drawings: keyboard, mouse, controller, bindings and devices, on a terminal and on the Linux console, and a refused rebind. Live also a private pad that drives the editor, is captured alone and rebinds a button.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/controls.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/nested.rs, tools/native/mios-controls/src/tui.rs, tools/native/mios-controls/src/pads.rs, tools/native/mios-controls/src/layout.rs
use super::{controls::*, inputd::pad::*, *};

/// The axes of the left trigger and of the d-pad.
const LEFT_TRIGGER: u16 = 2;
const DPAD: [u16; 2] = [0x10, 0x11];

/// An Xbox controller that only the editor reads: mios-inputd leaves pads with such a name alone.
struct Xbox(nested::Pad);
impl Xbox {
    fn new() -> Fallible<Xbox> {
        let keys = [
            SOUTH, EAST, NORTH, WEST, LB, RB, SELECT, START, GUIDE, L3, R3,
        ];
        let stick = |axis| (axis, [32767, -32768, 0, 128]);
        let trigger = |axis| (axis, [1023, 0, 0, 0]);
        let axes = [
            [0, 1].map(stick),
            [3, 4].map(stick),
            [LEFT_TRIGGER, 5].map(trigger),
            DPAD.map(|axis| (axis, [1, -1, 0, 0])),
        ];
        let name = format!("{}-xbox", Editor::PADS);
        let ids = [3, 0x045e, 0x0b12];
        Ok(Xbox(nested::Pad::with(&name, ids, &keys, &axes.concat())?))
    }
    /// Moves a button or axis there and back.
    fn push(&self, kind: u16, code: u16, value: i32) -> Check {
        self.0.send(kind, code, value)?;
        pause(0.08);
        self.0.send(kind, code, 0)?;
        pause(0.12);
        Ok(())
    }
    fn tap(&self, button: u16) -> Check {
        self.push(KEY, button, 1)
    }
    /// Taps a button; whether a second reader of the pad sees it, which it does not while one has the pad alone.
    fn tap_is_seen(&self, button: u16) -> Fallible<bool> {
        let mut second = open_device(Path::new(&self.0.node))?;
        drain(&mut second);
        self.tap(button)?;
        pause(0.3);
        let seen = drain(&mut second);
        Ok(seen
            .iter()
            .any(|(kind, _, value)| (*kind, *value) == (KEY, 1)))
    }
}

/// Every drawing by its name: what to do and what it then shows. `xbox` opens the controller, `devices` is in the list.
fn drawings(xbox: &str, devices: &str) -> [(&'static str, String); 7] {
    // Only the editor's own settings, which also name the pads it may take, let a capture last two minutes.
    let keyboard = "1 -> ┌ Keyboard | Space | Bksp
        c -> CAPTURE 11
        x -> key x ( | tmux-os";
    [
        ("keyboard", keyboard.into()),
        ("mouse", "2 -> ┌ Mouse | Side | Extra".into()),
        ("xbox", format!("{xbox} | LB | RT")),
        (
            "playstation",
            "f -> Controller: PlayStation | L1 | Options".into(),
        ),
        ("generic", "f f -> Controller: Generic | Guide".into()),
        (
            "bindings",
            "f -> Controller: Xbox\n4 -> ┌ Bindings | app-drawer".into(),
        ),
        ("devices", format!("5 -> ┌ Devices | {devices}")),
    ]
}

const REVERT: &str = "z y -> draft reverted to the saved map";
/// A tmux key moved onto a used one is a finding, which blocks saving. The draft stays for a picture.
/// The tenth layer holds the keys after tmux's prefix; only a narrow terminal spells out which layer is shown.
fn refuses_a_clash(editor: &Editor) -> Check {
    let saved = || fs::read(editor.saved()).ok();
    let before = saved();
    editor.play(
        "1 l l l l l l l l l l -> ┌ Keyboard
        c -> CAPTURE
        x -> key x (
        r c -> CAPTURE
        k -> new finding(s) | !tmux-os
        w -> apply blocked",
    )?;
    ensure(saved() == before, "a refused draft is not saved", saved())
}

/// Characters that the font of the Linux console lacks: all but ASCII and box lines.
fn odd(screen: &str) -> String {
    let odd = |c: &char| !c.is_ascii() && !('\u{2500}'..'\u{2580}').contains(c);
    screen.chars().filter(odd).collect()
}
/// The editor on the Linux console: labels in ASCII and plain lines.
fn on_the_console(editor: &Editor, xbox: &str) -> Check {
    editor.restart("linux")?;
    editor.play(&format!("wait -> MiOS Controls\n{xbox}"))?;
    let screen = editor.screen()?;
    ensure(odd(&screen).is_empty(), "plain characters", odd(&screen))
}

/// Everything that needs neither a desktop nor a pad.
fn draws() -> Check {
    let editor = Editor::start()?;
    editor.play("wait -> MiOS Controls | valid: |  finding(s)")?;
    let xbox = "3 f -> Controller: Xbox";
    let none = "[capture: listening on 0 controller(s)";
    for (name, script) in drawings(xbox, none) {
        editor.play(&script)?;
        if name == "playstation" {
            let odd = odd(&editor.screen()?);
            ensure(!odd.is_empty(), "a terminal gets real glyphs", odd)?;
        }
    }
    refuses_a_clash(&editor)?;
    editor.play(REVERT)?;
    editor.play(QUIT)?;
    on_the_console(&editor, xbox)?;
    editor.play(QUIT)
}

fn with_a_pad() -> Check {
    let plan = with_room()?.args(&["--layout", "pip", "--no-devices"]);
    needs(&["grim", "tmux"])?;
    nested::uinput()?;
    let mut s = plan.open()?;
    let pad = Xbox::new()?;
    let mut editor = Editor::start()?;
    let window = editor.show_in(&mut s, 8)?;
    s.dispatch(WHOLE)?;
    let shoot = |name: &str| -> Check {
        s.picture(name)?;
        write(&s.out.join(format!("{name}.txt")), &editor.screen()?);
        Ok(())
    };

    editor.play("wait -> MiOS Controls | valid: |  finding(s)")?;
    let xbox = format!("Controller: Xbox ({}", Editor::PADS);
    // It reads no other controller.
    let devices = format!("{} | [capture: listening on 1 controller(s)", Editor::PADS);
    for (name, script) in drawings(&format!("3 -> {xbox}"), &devices) {
        editor.play(&script)?;
        shoot(name)?;
    }

    // The pad drives the editor: the left trigger shows the previous view.
    let shows = |what: &str| editor.play(&format!("wait -> {what}"));
    pad.push(AXIS, LEFT_TRIGGER, 1023)?;
    shows("┌ Bindings | app-drawer")?;
    pad.push(AXIS, LEFT_TRIGGER, 1023)?;
    shows(&format!("{xbox} | (BTN_SOUTH)"))?;
    pad.push(AXIS, DPAD[0], 1)?;
    shows("(BTN_EAST)")?;
    pad.tap(SOUTH)?;
    pad.tap(EAST)?;

    let grabbed = format!("; grabbed {}", Editor::PADS);
    editor.play(&format!("c -> CAPTURE | {grabbed}"))?;
    let seen = pad.tap_is_seen(NORTH)?;
    shows("Y (BTN_NORTH)")?;
    ensure(!seen, "only the editor reads a captured pad", seen)?;
    // The editor lets go of the pad on another thread, a moment after it shows the button.
    pause(0.5);
    let seen = pad.tap_is_seen(START)?;
    ensure(seen, "others read it again after the capture", seen)?;
    editor.play("wait -> MOVING AROUND\nEscape -> Y (BTN_NORTH)")?;
    shoot("pad-capture")?;

    editor.play(
        "/ -> (Enter/Esc)
        =launch-browser -> Search \"launch-browser\"
        Enter -> Guide + BTN_NORTH on the Controller drawing
        r -> REBIND Guide + BTN_NORTH
        c -> CAPTURE",
    )?;
    pad.tap(WEST)?;
    let swapped = "Guide + BTN_NORTH <-> Guide + BTN_WEST (swapped)";
    shows(&format!("{swapped} | DRAFT | valid: |  finding(s)"))?;
    shoot("pad-rebind")?;
    editor.play(
        "u -> | saved |
        U -> DRAFT | valid: |  finding(s)
        w -> Write the draft
        y -> applied to | valid: |  finding(s)",
    )?;
    editor.has_saved(&["BTN_WEST = \"mios:launch-browser\""])?;
    refuses_a_clash(&editor)?;
    shoot("conflict")?;
    editor.play(REVERT)?;

    // The views keep working in the 3D room and back.
    for (script, name) in [("3 -> Controller: Xbox", "room"), ("1 -> Bksp", "flat")] {
        s.toggle_room()?;
        ensure(s.in_room() == (name == "room"), "the 3D room first", name)?;
        pause(1.5);
        s.focus(&window)?;
        editor.play(script)?;
        shoot(name)?;
    }
    editor.play(QUIT)?;
    on_the_console(&editor, "3 -> Controller: Xbox")?;
    shoot("console")?;
    editor.play(QUIT)?;
    // Other cases expect no private pad once it is their turn.
    drop((editor, pad));
    s.close()
}

pub const CASES: &[Case] = &[
    ("the binding editor draws every device", draws),
    ("a pad drives and rebinds the binding editor", with_a_pad),
];
