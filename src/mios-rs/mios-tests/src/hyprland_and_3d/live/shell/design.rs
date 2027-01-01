// AI-hint: Live tests of the one design of the shell in a private session: window buttons, app menu and status island are measured in a screenshot to be one row, and every surface is pictured.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/shell.rs, src/mios-rs/mios-tests/src/dock_and_shell_qml/design.rs, usr/share/mios/quickshell/Glass.qml, usr/share/mios/quickshell/GlassSurface.qml, usr/share/mios/quickshell/AppMenu.qml, usr/share/mios/quickshell/PanelWindow.qml
//! `MIOS_QUICKSHELL` names another Quickshell and `MIOS_HYPR3D_SO` another 3D room plugin. The pictures stay in
//! `MIOS_LIVE_OUT`.
use super::*;
use crate::dock_and_shell_qml::hud::theme;

/// The fills of the window buttons, as the theme names them.
const FILLS: [&str; 3] = ["error", "warning", "success"];

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}
fn button_size(theme: &Value) -> f64 {
    number(&theme["hyprbars"]["buttons"][0])
}
/// How far the tab's side curves out where it meets the window.
fn tab_curve(theme: &Value) -> f64 {
    let (round, bar) = (&theme["radius_px"], &theme["hyprbars"]["bar_height"]);
    number(round).min(number(bar)) / 2.0
}
fn rgb(hex: &Value) -> [u8; 3] {
    let hex = hex.as_str().unwrap_or_default();
    [1, 3, 5].map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
}
fn unlike(a: [u8; 3], b: [u8; 3]) -> u32 {
    a.iter().zip(b).map(|(a, b)| u32::from(a.abs_diff(b))).sum()
}

/// The first and last column, and the first and last row, of an area.
type Area = [[usize; 2]; 2];
/// The connected areas of a colour with at least this many pixels.
fn blobs(picture: &Picture, colour: [u8; 3], least: f64) -> Vec<Area> {
    let all = (0..picture.height).flat_map(|y| (0..picture.width).map(move |x| [x, y]));
    let alike = |&[x, y]: &[usize; 2]| unlike(picture.at(x, y), colour) <= 75;
    let mut left: BTreeSet<_> = all.filter(alike).collect();
    let mut found = Vec::new();
    while let Some(first) = left.pop_first() {
        let (mut blob, mut next) = (vec![first], 0);
        while let Some(&[x, y]) = blob.get(next) {
            next += 1;
            let beside = [[x + 1, y], [x, y + 1], [x.max(1) - 1, y], [x, y.max(1) - 1]];
            blob.extend(beside.into_iter().filter(|one| left.remove(one)));
        }
        if blob.len() as f64 >= least {
            let along = |axis: usize| blob.iter().map(move |place| place[axis]);
            found.push([0, 1].map(|i| [along(i).min().unwrap(), along(i).max().unwrap()]));
        }
    }
    found
}
fn centre(blob: &Area) -> [usize; 2] {
    blob.map(|[first, last]| (first + last).div_ceil(2))
}
/// The middle of a disc across (0) or down (1), finer than a pixel: on the line through its centre each pixel counts by
/// how far it has changed from the glass beside the disc to the disc's own colour.
fn middle(picture: &Picture, blob: &Area, axis: usize) -> f64 {
    let [first, last] = blob[axis];
    let line = first.saturating_sub(4)..(last + 5).min([picture.width, picture.height][axis]);
    let pixel = |at: usize| {
        let mut place = centre(blob);
        place[axis] = at;
        picture.at(place[0], place[1]).map(f64::from)
    };
    let (glass, disc) = (pixel(line.start), pixel(centre(blob)[axis]));
    let change = |colour: [f64; 3]| -> f64 {
        let part = |i: usize| (colour[i] - glass[i]) * (disc[i] - glass[i]);
        (0..3).map(part).sum()
    };
    let weight = |at: usize| (change(pixel(at)) / change(disc)).clamp(0.0, 1.0);
    let all: f64 = line.clone().map(weight).sum();
    line.map(|at| (at as f64 + 0.5) * weight(at)).sum::<f64>() / all
}

/// What is in the bar row, in the units that windows are placed in.
#[derive(Debug)]
struct Row {
    /// The middles of the window buttons, from left to right.
    buttons: Vec<[f64; 2]>,
    app_menu: Option<[f64; 4]>,
    island: Option<[f64; 4]>,
    /// Where the tab with the buttons ends, its curve into the window included.
    tab_end: f64,
}
impl Row {
    fn measure(picture: &Picture, scale: f64, all: &Value, menu: &Value, theme: &Value) -> Row {
        let (shell, size) = (&theme["shell"], button_size(theme) * scale);
        let height = number(&shell["edge_margin_px"]) + number(&shell["top_height_px"]) + 12.0;
        let part = picture.part(0, 0, picture.width / 2, (height * scale) as usize);
        // About as large as a button and as wide as high: not the tinted glass around it, nor a text cursor.
        let round = |blob: &Area| {
            let [width, height] = blob.map(|[first, last]| (last + 1 - first) as f64);
            let fits = |length: f64| (0.4..=1.4).contains(&(length / size));
            fits(width) && fits(height) && (0.7..=1.4).contains(&(width / height))
        };
        let button = |fill: &str| {
            let fill = rgb(&theme[fill]);
            // Two fills are so alike that a button passes for the other one too: the closest is meant.
            let away = |blob: &Area| {
                let [x, y] = centre(blob);
                unlike(part.at(x, y), fill)
            };
            let all = blobs(&part, fill, 12.0 * scale * scale).into_iter();
            let blob = all.filter(round).min_by_key(away)?;
            Some([0, 1].map(|axis| middle(picture, &blob, axis) / scale))
        };
        let mut buttons: Vec<_> = FILLS.into_iter().filter_map(button).collect();
        buttons.sort_by(|a, b| a[0].total_cmp(&b[0]));
        buttons.dedup();
        let tabs = menu["tabs"].as_array().into_iter().flatten();
        Row {
            buttons,
            app_menu: layers(all, &["mios-appmenu"]).first().copied(),
            island: layers(all, &["mios-topbar"]).first().copied(),
            tab_end: tabs
                .map(|tab| number(&tab["right"]))
                .fold(f64::NAN, f64::max),
        }
    }
    /// How far the middles are apart from top to bottom; none if fewer than four show or one has no middle.
    fn uneven(&self) -> Option<f64> {
        let bars = self.app_menu.iter().chain(&self.island);
        let middles = bars.map(|[_, y, _, height]| y + height / 2.0);
        let all: Vec<f64> = middles.chain(self.buttons.iter().map(|at| at[1])).collect();
        let most = |pick: fn(f64, f64) -> f64| all.iter().copied().reduce(pick);
        let complete = all.len() >= 4 && all.iter().all(|at| at.is_finite());
        complete.then_some(most(f64::max)? - most(f64::min)?)
    }
    fn is_one_line(&self) -> Check {
        let level = self.uneven().is_some_and(|by| by <= 1.0);
        ensure(level, "the bar row has one middle line", self)
    }
    fn is_spaced(&self, theme: &Value) -> Check {
        let (inset, gap) = (
            &theme["shell"]["inset_px"],
            &theme["shell"]["edge_margin_px"],
        );
        let near = |seen: f64, token: &Value| (seen - number(token)).abs() <= 1.0;
        let apart = |two: &[[f64; 2]]| two[1][0] - two[0][0] - button_size(theme);
        let menu = self.app_menu.map_or(f64::NAN, |[x, ..]| x);
        let complete = self.buttons.len() == 3 && self.app_menu.is_some() && self.island.is_some();
        each!(self;
            "three buttons, the app menu and the island show" => complete,
            &format!("the buttons are the inset of {inset} apart") =>
                self.buttons.windows(2).all(|two| near(apart(two), inset)),
            &format!("the app menu is the gap of {gap} from the tab") =>
                near(menu - (self.tab_end - tab_curve(theme)), gap)
        )
    }
}

/// A session with this checkout's shell and shipped theme, and one window that shows nothing of the person's.
struct Desk {
    s: Session,
    shell: Shell,
    theme: Value,
    window: String,
}
/// One pixel is one unit, the small output is no phone, and the focused window shows its buttons without a pointer.
fn plan() -> Plan {
    Plan::default()
        .set("desktop.mobile", "enabled", "false")
        .set("desktop.nested.targets.pip", "scale_mode", "\"native\"")
        .set("desktop.hyprland.hyprbars.config", "reveal_on", "\"focus\"")
}
impl Desk {
    /// The status island has these items. Only with few of them has the raised tab room beside it.
    fn open(mut plan: Plan, items: &str) -> Fallible<Desk> {
        let program = quickshell()?;
        needs(&["alacritty", "grim"])?;
        let (theme, _) = theme("")?;
        // The person's own settings would change the look.
        let theirs = ["MIOS_USER_TOML", "MIOS_USER_TOML_D"];
        for name in theirs {
            plan = plan.env(name, "/nonexistent");
        }
        let mut s = plan.open()?;
        for name in theirs {
            s.host.env.insert(name.into(), "/nonexistent".into());
        }
        let file = s.out.join("theme.json");
        write(&file, &theme.to_string());
        let terminal = desktop_is_up(&s)?;
        let shell = Shell::new("shell", &program, &qml("Nested.qml"))
            .env("MIOS_THEME_BRIDGE", file.display())
            .env("MIOS_NESTED_TOPBAR_ITEMS", items);
        shell.start(&mut s, &STATE, Value::is_object)?;
        s.act(&terminal, "close({W})")?;
        let window = s.terminal("Alacritty", "Alacritty", "exec sleep 900")?;
        s.focus(&window)?;
        pause(1.5);
        Ok(Desk {
            s,
            shell,
            theme,
            window,
        })
    }
    /// Puts the pointer low in the window, where it covers no bar.
    fn park(&self, pointer: &Pointer) -> Check {
        let place = self.s.place(&self.window).ok_or("the window is gone")?;
        let [x, y, width, height] = place;
        let low = [x + width / 2.0, y + (height - 12.0).max(1.0)];
        pointer.act(&self.s, &self.s.monitor(), low, "hover")?;
        pause(1.5);
        Ok(())
    }
    fn row(&self, name: &str) -> Fallible<Row> {
        let picture = self.s.picture(name)?;
        let scale = number(&self.s.monitor()["scale"]);
        let menu = self.shell.ask(&self.s, &["appmenu", "state"]);
        let all = self.s.json("layers");
        Ok(Row::measure(&picture, scale, &all, &menu, &self.theme))
    }
    fn maximized_row(&self, pointer: &Pointer, name: &str) -> Fallible<Row> {
        pip::screen(&self.s, &self.window, "maximized", "set")?;
        pause(1.5);
        self.park(pointer)?;
        let row = self.row(name)?;
        pip::screen(&self.s, &self.window, "maximized", "unset")?;
        pause(1.0);
        Ok(row)
    }
    /// Pictures what one call to the shell opens and another closes.
    fn pictured(&self, name: &str, open: &str, close: &str) -> Check {
        let call = |call: &str| {
            let told = self.shell.ask(&self.s, &Vec::from_iter(call.split(' ')));
            pause(1.5);
            ensure(!told.is_null(), &format!("the shell knows {call}"), told)
        };
        call(open)?;
        self.s.picture(name)?;
        call(close)
    }
}

fn bar_row_is_one_line() -> Check {
    let mut d = Desk::open(plan(), "app_menu,clock")?;
    let pointer = Pointer::build(&d.s.out)?;
    let row = d.maximized_row(&pointer, "maximized")?;
    row.is_one_line()?;
    row.is_spaced(&d.theme)?;

    let output = d.s.monitor();
    let (width, height) = extent(&output);
    pip::screen(&d.s, &d.window, "fullscreen", "set")?;
    pause(1.5);
    // At the top edge the pointer brings the bars back.
    for at in [[width / 2.0, height / 2.0], [width - 3.0, 0.0]] {
        pointer.act(&d.s, &output, at, "hover")?;
        pause(1.5);
    }
    d.row("fullscreen-revealed")?.is_one_line()?;
    pip::screen(&d.s, &d.window, "fullscreen", "unset")?;

    // Bars 12 taller push the window down by 12 with its tab, but their own middle only by 6.
    let mut taller = d.theme.clone();
    taller["design"]["bar_px"] = json!(number(&taller["design"]["bar_px"]) + 12.0);
    write(&d.s.out.join("theme.json"), &taller.to_string());
    d.shell.start(&mut d.s, &STATE, Value::is_object)?;
    d.s.focus(&d.window)?;
    let row = d.maximized_row(&pointer, "taller-bars")?;
    let parted = row.uneven().is_some_and(|by| by > 1.0);
    ensure(parted, "bars taller than the tab are noticed", &row)?;
    d.s.close()
}

const ITEMS: &str = "app_menu,network,sound,clock,power";

fn every_surface_is_pictured() -> Check {
    let mut d = Desk::open(plan(), ITEMS)?;
    let pointer = Pointer::build(&d.s.out)?;
    d.s.picture("idle")?;
    d.park(&pointer)?;
    d.s.picture("window-tab")?;
    for popup in "Calendar Power Sound Network Sysmon Settings".split(' ') {
        d.pictured(popup, &format!("topbar open{popup}"), "topbar close")?;
    }
    let preview = format!("dock-preview window {}", d.window);
    d.pictured("app-menu", "appmenu openMenu 0", "appmenu close")?;
    d.pictured("dock-preview", &preview, "dock-preview close")?;
    d.pictured("search", "search toggle", "search toggle")?;
    d.pictured("drawer", "drawer toggle", "drawer toggle")?;

    // These two are programs of their own beside the shell.
    for (name, file) in [("keymap", "Keymap.qml"), ("secret", "SecretPrompt.qml")] {
        let mut own = Shell::new(name, &d.shell.program, &qml(file))
            .env("MIOS_SECRET_PROMPT_TITLE", "Design fixture")
            .env("MIOS_SECRET_PROMPT_MSG", "Nothing is read.");
        own.env.extend(d.shell.env.iter().cloned());
        let pid = own.launch(&mut d.s)?;
        pause(4.0);
        if name == "keymap" {
            let told = own.ask(&d.s, &["keymap", "toggle"]);
            ensure(!told.is_null(), "the keymap opens", d.s.log(name))?;
            pause(1.5);
        }
        d.s.picture(name)?;
        ensure(running(pid), &format!("{file} runs"), d.s.log(name))?;
        d.s.stop(pid);
    }
    pip::screen(&d.s, &d.window, "fullscreen", "set")?;
    pause(1.5);
    d.s.picture("fullscreen")?;
    d.s.close()
}
fn the_room_is_pictured() -> Check {
    Host::here()?;
    let path = format!("{:?}", plugin("hypr3d")?);
    let plan = plan().set("desktop.hyprland.hypr3d", "path", &path);
    let d = Desk::open(plan, ITEMS)?;
    d.s.toggle_room()?;
    pause(3.0);
    d.s.picture("room")?;
    d.pictured("room-power", "topbar openPower", "topbar close")?;
    d.s.toggle_room()?;
    d.s.close()
}

/// A screenshot with smooth discs of the fills at these middles on dark glass, and a text cursor in the first fill.
fn drawn(buttons: &[[f64; 2]], theme: &Value, scale: usize) -> Picture {
    let (width, height, size) = (464 * scale, 60 * scale, scale as f64);
    let fills = FILLS.map(|fill| rgb(&theme[fill]));
    let mut bytes = format!("P6\n{width} {height}\n255\n").into_bytes();
    for (y, x) in (0..height).flat_map(|y| (0..width).map(move |x| (y, x))) {
        let cursor = (20..28).contains(&(x / scale)) && (14..30).contains(&(y / scale));
        let mut pixel = if cursor { fills[0] } else { [40, 50, 60] };
        for (at, fill) in buttons.iter().zip(fills) {
            let away = [x, y].map(|n| (n as f64 + 0.5) / size);
            let away = (away[0] - at[0]).hypot(away[1] - at[1]);
            let cover = ((button_size(theme) / 2.0 - away) * size + 0.5).clamp(0.0, 1.0);
            let mix = |i: usize| f64::from(pixel[i]) * (1.0 - cover) + f64::from(fill[i]) * cover;
            pixel = [0, 1, 2].map(|i| mix(i).round() as u8);
        }
        bytes.extend(pixel);
    }
    Picture::read(&bytes).unwrap()
}
fn measured_right() -> Check {
    let (theme, _) = theme("")?;
    let token = |name: &str| number(&theme["shell"][name]);
    let (gap, bar) = (token("edge_margin_px"), token("top_height_px"));
    let (line, step) = (gap + bar / 2.0, button_size(&theme) + token("inset_px"));
    let buttons = [0.0, 1.0, 2.0].map(|i| [50.3 + i * step, line]);
    let (tab_end, menu, top) = (150.0, 150.0 - tab_curve(&theme) + gap, "mios-topbar");
    let look = |buttons: &[[f64; 2]], menu: f64, island: &str, scale: usize| {
        let layer =
            |name: &str, x: f64| json!({"namespace": name, "x": x, "y": gap, "w": 90, "h": bar});
        let all = json!([layer("mios-appmenu", menu), layer(island, 250.0)]);
        let state = json!({"tabs": [{"right": 60}, {"right": tab_end}]});
        let picture = drawn(buttons, &theme, scale);
        Row::measure(&picture, scale as f64, &all, &state, &theme)
    };
    for scale in [1, 2] {
        let row = look(&buttons, menu, top, scale);
        let pairs = || row.buttons.iter().flatten().zip(buttons.iter().flatten());
        let found = pairs().count() == 6 && pairs().all(|(seen, at)| (seen - at).abs() < 0.1);
        ensure(found, &format!("the buttons are at {buttons:?}"), &row)?;
        row.is_one_line()?;
        row.is_spaced(&theme)?;
    }
    let moved = |which: usize, x: f64, y: f64| {
        let mut all = buttons;
        all[which] = [all[which][0] + x, all[which][1] + y];
        all.to_vec()
    };
    let (all, two) = (buttons.to_vec(), buttons[..2].to_vec());
    for (what, buttons, menu, island, why) in [
        (
            "a button too low",
            moved(1, 0.0, 1.4),
            menu,
            top,
            "one middle line",
        ),
        (
            "a button too high",
            moved(2, 0.0, -1.4),
            menu,
            top,
            "one middle line",
        ),
        (
            "a button too far right",
            moved(2, 1.4, 0.0),
            menu,
            top,
            "the inset",
        ),
        ("two buttons", two, menu, top, "three buttons"),
        ("no island", all.clone(), menu, "other", "three buttons"),
        (
            "the app menu too far right",
            all,
            menu + 1.4,
            top,
            "the gap",
        ),
    ] {
        let row = look(&buttons, menu, island, 1);
        let judged = row.is_one_line().and_then(|()| row.is_spaced(&theme));
        let judged = judged.err().map(|e| e.to_string()).unwrap_or_default();
        let wanted = format!("{what} is refused for {why}");
        ensure(judged.contains(why), &wanted, (judged, row))?;
    }
    let mut lost = look(&buttons, menu, top, 1);
    lost.buttons[1][1] = f64::NAN;
    ensure(lost.uneven().is_none(), "a lost middle is no row", &lost)?;
    let few = look(&buttons[..1], menu, "other", 1);
    ensure(few.uneven().is_none(), "two things are no row", &few)
}

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("the bar row is measured right in a drawn screenshot", measured_right),
    ("window buttons, app menu and status island are one evenly spaced row", bar_row_is_one_line),
    ("every surface of the shell opens for its picture", every_surface_is_pictured),
    ("the 3D room and a popup in it open for their pictures", the_room_is_pictured),
];
