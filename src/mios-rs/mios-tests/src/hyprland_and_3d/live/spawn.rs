// AI-hint: Live tests of windows opening in the 3D room at their flat size: plan per output, fit, cascade, pixel detail, room toggle, MiOS terminal and browser, stills; and the Hypr3D patches on their upstream source.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tests/fixtures/hypr3d-retina, tools/native/mios-gen/src/hypr3d_spawn.rs, usr/share/mios/hyprland/patches/hypr3d-mios-retina-spawn.patch, usr/share/mios/hyprland/patches/hypr3d-mios-enter-morph-scale.patch
//! M is a window's size on screen in the room over its flat size: 1 shows one texel per pixel and text as on the desktop.
use super::*;
use std::array::from_fn;

const QML: &str = "/usr/lib64/qt6/bin/qml";
const ALACRITTY: &str = "/etc/skel/.config/alacritty/alacritty.toml";
const BROWSER: &str = "/usr/lib/mios/portal/mios-portal";
const OUTPUT: &str = "MIOS-SPAWN";
/// No tilt or lift, which change a window's outline, and no bars or opening effects.
const LEVEL: &str = "spawn.tilt_angle_deg=0 spawn.eyeline_offset_m=0 config.render.stills=true";
/// The nearest distance the plugin places a window at. The shipped one is nearer and has its own row.
const STEADY: &str = "spawn.tilt_angle_deg=0 spawn.eyeline_offset_m=0 config.render.stills=true spawn.reading_distance_m=0.6";
/// Across and down.
type Pair = [f64; 2];
/// Left, top, right and bottom.
type Edges = [f64; 4];

fn ensure(holds: bool, what: impl Into<String>) -> Check {
    if holds {
        return Ok(());
    }
    Err(what.into().into())
}
fn near<const N: usize>(what: &str, got: [f64; N], want: [f64; N], by: f64) -> Check {
    let close = (0..N).all(|i| (got[i] - want[i]).abs() <= by);
    ensure(close, format!("{what}: {got:?}, not {want:?} +-{by}"))
}

type Colour = [u8; 3];
const RED: Colour = [255, 0, 0];
const GREEN: Colour = [0, 255, 0];
const BLUE: Colour = [0, 0, 255];
const YELLOW: Colour = [255, 255, 0];
const CYAN: Colour = [0, 255, 255];
const MAGENTA: Colour = [255, 0, 255];

/// The edges and centre of a solid marker at least `size` pixels across.
fn marker(picture: &Picture, colour: Colour, size: usize) -> Option<(Edges, Pair)> {
    let on = |v: u8, on: u8| if on > 0 { v > 200 } else { v < 70 };
    let pixels: Vec<Colour> = picture.pixels().collect();
    // How far each pixel of a row is lit upwards.
    let mut lit = vec![0; picture.width];
    let (mut edges, mut count) = ([usize::MAX, usize::MAX, 0, 0], 0);
    for (y, row) in pixels.chunks(picture.width).enumerate() {
        for (lit, p) in lit.iter_mut().zip(row) {
            *lit = if (0..3).all(|i| on(p[i], colour[i])) {
                *lit + 1
            } else {
                0
            };
        }
        let mut x = 0;
        for run in lit.chunk_by(|a, b| (*a < size) == (*b < size)) {
            let [left, top, right, _] = edges;
            if run[0] >= size && run.len() >= size {
                edges = [
                    left.min(x),
                    top.min(y + 1 - size),
                    right.max(x + run.len()),
                    y + 1,
                ];
                count += run.len();
            }
            x += run.len();
        }
    }
    let [left, top, right, bottom] = edges;
    if count == 0 || count * 10 < (right - left) * (bottom + 1 - top - size) * 8 {
        return None;
    }
    let edges = edges.map(|v| v as f64);
    Some((edges, from_fn(|i| (edges[i] + edges[i + 2]) / 2.0)))
}
fn light(p: Colour) -> f64 {
    let [r, g, b] = p.map(f64::from);
    (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0
}
/// How far a one-pixel grating still goes from dark to bright along a row.
fn contrast(picture: &Picture, from: f64, to: f64, y: f64) -> f64 {
    let row = picture.part(from as usize, y as usize, (to - from) as usize, 1);
    let mut seen: Vec<f64> = row.pixels().map(light).collect();
    seen.sort_by(f64::total_cmp);
    let at = |part: f64| seen.get((part * seen.len().saturating_sub(1) as f64) as usize);
    at(0.95).zip(at(0.05)).map_or(0.0, |(high, low)| high - low)
}
/// The height of the dark ink in a box, without the room's crosshair at the picture's centre.
fn ink(picture: &Picture, edges: Edges) -> f64 {
    let [left, top, right, bottom] = edges.map(|v| v.round().max(0.0) as usize);
    let part = picture.part(left, top, right - left, bottom - top);
    let off = |at: usize, whole: usize| (at as f64 - whole as f64 / 2.0).abs() > 14.0;
    let ink = |x: usize, y: usize| {
        let clear = off(x + left, picture.width) || off(y + top, picture.height);
        clear && light(part.at(x, y)) < 0.5
    };
    let dark = |y: &usize| (0..part.width).any(|x| ink(x, *y));
    let rows: Vec<usize> = (0..part.height).filter(dark).collect();
    rows.last().map_or(0.0, |last| (last - rows[0] + 1) as f64)
}

/// What a picture shows of a test card: two markers around the middle, a grating, three lines of text, four corners.
#[derive(Clone, Debug)]
struct Seen {
    first: Pair,
    centre: Pair,
    /// From the first marker to the second.
    far: Pair,
    grating: f64,
    ink: [f64; 3],
    /// The window's edges where a corner shows them.
    edges: [Option<f64>; 4],
}
impl Seen {
    fn look(picture: &Picture, [one, two]: [Colour; 2], window: &Window) -> Fallible<Seen> {
        let of = |colour: Colour| marker(picture, colour, window.least);
        let ((r, a), (_, b)) = of(one).zip(of(two)).ok_or("no markers")?;
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        // The lines below the first marker, in its own heights and widths.
        let (lines, wide) = match window.program {
            "terminal" => ([[1.5, 2.0], [2.0, 2.5], [2.5, 3.0]], 5.0),
            _ => ([[1.25, 1.85], [2.0, 2.6], [2.75, 3.2]], 7.0),
        };
        let line = |line: Pair| {
            let [top, bottom] = line.map(|v| r[1] + v * h);
            ink(picture, [r[0], top, r[0] + wide * w, bottom])
        };
        let corners = [YELLOW, CYAN, MAGENTA, GREEN];
        let corners = corners.map(|colour| marker(picture, colour, 5));
        let edge = |one: usize, two: usize, side: usize| {
            let found = [one, two].into_iter().filter_map(|at| corners[at]);
            let more = if side < 2 { f64::min } else { f64::max };
            found.map(|corner| corner.0[side]).reduce(more)
        };
        Ok(Seen {
            first: a,
            centre: from_fn(|i| (a[i] + b[i]) / 2.0),
            far: from_fn(|i| b[i] - a[i]),
            grating: contrast(picture, r[0] + 1.5 * w, r[0] + 4.0 * w, a[1]),
            ink: lines.map(line),
            edges: [edge(0, 2, 0), edge(0, 1, 1), edge(1, 3, 2), edge(2, 3, 3)],
        })
    }
    fn m(&self, flat: Pair) -> Pair {
        from_fn(|i| self.far[i] / flat[i])
    }
    /// Every line of text as high as on the flat desktop.
    fn reads_like(&self, flat: &Seen) -> Check {
        ensure(!flat.ink.contains(&0.0), "no text on the desktop")?;
        near("text", self.ink, flat.ink, 1.0)
    }
    /// The negative control: this text is plainly not at its flat size.
    fn reads_unlike(&self, flat: &Seen) -> Check {
        let part = self.ink.iter().sum::<f64>() / flat.ink.iter().sum::<f64>();
        ensure((part - 1.0).abs() > 0.04, format!("text at {part}"))
    }
    /// All four edges are on an output of this size.
    fn whole(&self, output: Pair) -> bool {
        let on = |i: usize| self.edges[i].is_some_and(|v| v > 0.0 && v < output[i % 2]);
        (0..4).all(on)
    }
}

/// An output as `mios-gen hyprland-3d-spawn` plans it. The rows of room.rs prove that plan.
struct Room {
    plan: Value,
    scale: f64,
}
impl Room {
    fn new(told: &str, monitor: &Value) -> Fallible<Room> {
        let plan = serde_json::from_str::<Value>(told)?["outputs"][0].take();
        let scale = monitor["scale"].as_f64().ok_or("no scale")?;
        Ok(Room { plan, scale })
    }
    fn of(&self, key: &str) -> f64 {
        let value = self.plan.pointer(&format!("/{key}"));
        value.and_then(Value::as_f64).unwrap_or(f64::NAN)
    }
    fn pair(&self, key: &str) -> Pair {
        from_fn(|i| self.of(&format!("{key}/{i}")))
    }
    /// M of the plugin's own placement.
    fn stock(&self) -> f64 {
        self.of("stock_magnification")
    }
    fn pixels(&self) -> Pair {
        self.pair("logical").map(|v| v * self.scale)
    }
    /// The middle of the work area, in pixels.
    fn centre(&self) -> Pair {
        let bars = self.of("plugin_keys/safe_top") - self.of("plugin_keys/safe_bottom");
        let [w, h] = self.pixels();
        [w / 2.0, (h + bars * self.scale) / 2.0]
    }
    /// Where the room shows a point of the flat desktop: the layout shrinks towards the middle of the view.
    fn shown(&self, flat: Pair, m: f64) -> Pair {
        let middle = self.pixels().map(|v| v / 2.0);
        from_fn(|i| middle[i] + (flat[i] - middle[i]) * m)
    }
    /// The share at which a window is no larger than this box.
    fn share(&self, key: &str, window: Pair) -> f64 {
        let most = self.pair(key);
        (most[0] / window[0]).min(most[1] / window[1]).min(1.0)
    }
    /// Whether a window lies in the work area less its margin.
    fn holds(&self, edges: Edges) -> bool {
        let (middle, most) = (self.centre(), self.pair("fit_box"));
        let by = |i: usize| most[i] * self.scale / 2.0 + 2.0;
        (0..4).all(|i| (edges[i] - middle[i % 2]).abs() <= by(i % 2))
    }
    /// The plugin's own numbers are this plan.
    fn planned(&self, line: &str) -> Check {
        let mode = [field(line, "exact"), field(line, "fit")];
        ensure(mode == [Some("1"), Some("resize")], format!("off: {line}"))?;
        for (key, planned) in [("scale", "window_scale"), ("d", "spawn_distance")] {
            near(key, [figure(line, key)?], [self.of(planned)], 5e-5)?;
        }
        let area = field(line, "area").and_then(|area| area.rsplit(',').next());
        let (w, h) = area.and_then(|a| a.split_once('x')).ok_or("no area")?;
        near("area", [w.parse()?, h.parse()?], self.pair("fit_box"), 5e-4)?;
        let [w, h] = self.pair("spawn_box");
        let same = field(line, "spawnBox") == Some(&format!("{w}x{h}"));
        ensure(same, format!("spawn box not {w}x{h}: {line}"))
    }
    /// The control: with the policy off, windows open at the plugin's own scale, which is not the plan's.
    fn unplanned(&self, line: &str) -> Check {
        let mode = [field(line, "exact"), field(line, "fit")];
        ensure(mode == [Some("0"), Some("off")], format!("on: {line}"))?;
        near("scale", [figure(line, "scale")?], [0.5], 5e-5)?;
        let flat = (self.of("window_scale") - 0.5).abs() <= 0.01;
        let flat = flat || (figure(line, "M")? - 1.0).abs() <= 0.02;
        ensure(!flat, format!("flat by itself: {line}"))
    }
}
/// `key=value` in a line of the plugin's status.
fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let words = line.split_whitespace();
    let mut named = words.filter_map(|word| word.split_once('='));
    named.find(|word| word.0 == key).map(|word| word.1)
}
fn figure(line: &str, key: &str) -> Fallible<f64> {
    let value = field(line, key).ok_or(format!("no {key} in: {line}"))?;
    Ok(value.parse()?)
}
/// Windows are thin glass slabs, with at most four glass snapshots. A slab grows while its window opens.
fn slabs(status: &str) -> Check {
    let depths = status.lines().filter_map(|line| figure(line, "depth").ok());
    near("slab", [depths.fold(0.0, f64::max)], [0.008], 5e-4)?;
    let slots = |line| figure(line, "glassSlots").ok();
    let slots = status.lines().rev().find_map(slots);
    let few = slots.is_some_and(|n| n <= 4.0);
    ensure(few, format!("{slots:?} snapshots"))
}
/// The brightest grey at the crosshair, the dock and the status island of a 1080p picture.
fn bright(picture: &Picture) -> [f64; 3] {
    let (x, y, h) = (picture.width / 2, picture.height / 2, picture.height);
    let grey = |p: Colour| {
        let [r, g, b] = p.map(f64::from);
        0.299 * r + 0.587 * g + 0.114 * b
    };
    let peak = |part: Picture| part.pixels().map(grey).fold(0.0, f64::max);
    [
        peak(picture.part(x - 14, y - 14, 28, 28)),
        peak(picture.part(x - 300, h - 70, 600, 50)),
        peak(picture.part(x - 330, 8, 660, 26)),
    ]
}
fn clean(peaks: [f64; 3]) -> bool {
    peaks.iter().all(|peak| *peak < 200.0)
}

/// An output: name, width, height, scale, transform, a usual and an oversized window.
type Output = (&'static str, u32, u32, f64, u8, Pair, Pair);
#[rustfmt::skip]
const OUTPUTS: [Output; 4] = [
    ("landscape", 1920, 1080, 1.0, 0, [900.0, 560.0], [2400.0, 1400.0]),
    ("phone", 1170, 2532, 3.0, 0, [300.0, 500.0], [600.0, 1000.0]),
    ("portrait", 1920, 1080, 1.0, 1, [640.0, 560.0], [1400.0, 2200.0]),
    ("1440p at 1.25", 2560, 1440, 1.25, 0, [900.0, 560.0], [2600.0, 1500.0]),
];

/// A window that tests/fixtures/hypr3d-retina/window.sh starts.
struct Window {
    program: &'static str,
    /// None: as the desktop's placement rule opens it.
    size: Option<Pair>,
    /// It refuses a smaller size.
    fixed: bool,
    /// The smallest marker that counts; larger than the corners when two windows are open.
    least: usize,
    markers: [Colour; 2],
}
fn window(program: &'static str, size: Option<Pair>) -> Window {
    Window {
        program,
        size,
        fixed: false,
        least: 5,
        markers: [RED, BLUE],
    }
}

/// A session with a virtual output of any mode, and the room's plugin.
struct Desk {
    session: Session,
    /// "" is the session's own output.
    output: &'static str,
    plugin: String,
    windows: Vec<u32>,
}
impl Desk {
    /// The programs and files are checked before anything opens.
    fn open(output: &'static str, programs: &[&str], paths: &[&str]) -> Fallible<Desk> {
        Host::here()?;
        needs(programs)?;
        paths.iter().try_for_each(needs_path)?;
        let installed = setting(&["desktop", "hyprland", "hypr3d", "path"]);
        let plugin = std::env::var("MIOS_HYPR3D_SO");
        let plugin = plugin.unwrap_or_else(|_| installed.as_str().unwrap().into());
        needs_path(&plugin)?;
        let hypr3d = "desktop.hyprland.hypr3d";
        let mut plan = Plan::default()
            .set(hypr3d, "path", &format!("'{plugin}'"))
            .set("desktop.hyprland.hyprglass.config", "edge_pass", "0.0")
            .set("desktop.nested", "terminal_argv", "['/usr/bin/true']");
        if !output.is_empty() {
            let world = format!("{hypr3d}.config.world");
            plan = plan.set(&world, "monitor", &format!("'{output}'"));
        }
        // No settings of the person or the host.
        let layers = ["HOST_TOML", "HOST_TOML_D", "USER_TOML", "USER_TOML_D"];
        let layers = layers.map(|layer| (format!("MIOS_{layer}"), "/nonexistent/mios".into()));
        plan.env.extend(layers.clone());
        let mut session = plan.open()?;
        session.host.env.extend(layers);
        session.host.env.remove("MIOS_DESKTOP_HARDWARE_PROFILE");
        if !output.is_empty() {
            session.ctl(&["output", "create", "headless", output]);
        }
        let desk = Desk {
            session,
            output,
            plugin,
            windows: Vec::new(),
        };
        // Some graphics drivers give a headless output of a nested session no picture and no size.
        let drawn = || desk.monitor().filter(|m| m["width"].as_u64() > Some(0));
        if wait(10.0, drawn).is_none() {
            skip("needs a graphics driver that draws a headless output in a nested session")?;
        }
        Ok(desk)
    }
    fn monitor(&self) -> Option<Value> {
        let all = self.session.json("monitors");
        let ours = |m: &&Value| self.output.is_empty() || m["name"] == self.output;
        all.as_array()?.iter().find(ours).cloned()
    }
    fn active(&self) -> bool {
        let told = self.session.ask("tostring(hl.plugin.hypr3d.active())");
        told.contains("true")
    }
    /// The plugin's status file, which the session keeps apart from the desktop's.
    fn status_file(&self) -> Fallible<PathBuf> {
        let files = fs::read_dir(self.session.runtime.join("private"))?;
        let ours = |f: &PathBuf| f.to_string_lossy().ends_with("-hypr3d-status.txt");
        let found = files.flatten().map(|f| f.path()).find(ours);
        found.ok_or_else(|| "the session has no hypr3d-status.txt".into())
    }
    fn status(&self) -> Fallible<String> {
        let bytes = fs::read(self.status_file()?)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    /// The last line of the status that starts so.
    fn line(&self, start: &str) -> Fallible<String> {
        let status = self.status()?;
        let line = status.lines().rev().find(|line| line.starts_with(start));
        Ok(line.ok_or(format!("no {start} in the status"))?.into())
    }
    /// A closed room without windows or remembered places on this output, with these changes
    /// ("table.key=value ..." of the room's settings) and the opening policy on or off for the next toggle.
    fn fresh(&mut self, output: Output, changes: &str, policy: bool) -> Fallible<Room> {
        if self.active() {
            self.session.toggle_room()?;
        }
        for pid in std::mem::take(&mut self.windows) {
            self.session.stop(pid);
        }
        let mut plan = Plan {
            settings: fs::read_to_string(self.session.out.join("mios.toml"))?,
            ..Plan::default()
        };
        for change in changes.split_whitespace() {
            let (key, value) = change.split_once('=').unwrap();
            let (table, key) = key.rsplit_once('.').unwrap();
            plan = plan.set(&format!("desktop.hyprland.hypr3d.{table}"), key, value);
        }
        // The plan is asked for as if the policy were on.
        let [asked, used] = ["plan.toml", "room.toml"].map(|name| self.session.out.join(name));
        write(&asked, &plan.settings);
        if !policy {
            // Hypr3D's own placement; the MiOS patches ship other defaults, flat at 1080p.
            plan = plan
                .set("desktop.hyprland.hypr3d.spawn", "criterion", "'fixed'")
                .set(
                    "desktop.hyprland.hypr3d.config.windows",
                    "window_scale",
                    "0.5",
                )
                .set(
                    "desktop.hyprland.hypr3d.config.windows",
                    "spawn_distance",
                    "5.0",
                );
        }
        write(&used, &plan.settings);
        let used = ("MIOS_VENDOR_TOML".into(), used.display().to_string());
        self.session.host.env.extend([used]);
        self.session.ctl(&["plugin", "unload", &self.plugin]);
        let told = self.session.ctl(&["plugin", "load", &self.plugin]);
        let loaded = self.session.ask("tostring(hl.plugin.hypr3d ~= nil)");
        ensure(loaded.contains("true"), told)?;
        if !self.output.is_empty() {
            self.set_output(output)?;
        }
        self.session.eval("hl.config({decoration={rounding=0,active_opacity=1,inactive_opacity=1,dim_inactive=false,shadow={enabled=false},blur={enabled=false}},cursor={invisible=true}})")?;
        let monitor = self.monitor().ok_or("no output")?;
        let name = monitor["name"].as_str().unwrap_or_default();
        let plan = self.session.run(&self.session.host.launcher);
        let plan = plan.args(["hyprland-3d-spawn", "--output", name]);
        Room::new(&plan.env("MIOS_VENDOR_TOML", asked).ok()?, &monitor)
    }
    /// The session sets a new output's scale once by itself, so this asks until ours and the bars have stayed.
    fn set_output(&self, (_, w, h, scale, turn, ..): Output) -> Check {
        let rule = format!("hl.monitor({{output='{OUTPUT}',mode='{w}x{h}',position='4000x0',scale={scale},transform={turn}}})");
        let mut stayed = 0;
        let ready = wait(20.0, || {
            let m = self.monitor()?;
            let size = m["width"] == w && m["height"] == h && m["transform"] == turn;
            if size && (m["scale"].as_f64()? - scale).abs() < 0.01 {
                let bar = |side: usize| m["reserved"][side].as_f64().is_some_and(|v| v > 0.0);
                stayed += u32::from(bar(1) && bar(3));
            } else {
                stayed = 0;
                self.session.eval(&rule).ok()?;
            }
            (stayed > 20).then_some(())
        });
        ready.ok_or_else(|| format!("not the output asked for: {:?}", self.monitor()))?;
        let focus = format!("focus({{monitor='{OUTPUT}'}})");
        self.session.dispatch(&focus).map(drop)
    }
    /// Opens the room with the real toggle and waits until it has stopped moving.
    fn enter(&self) -> Check {
        fs::write(self.status_file()?, "")?;
        self.session.toggle_room()?;
        ensure(self.active(), "the toggle did not open the room")?;
        let still = |line: &String| {
            let is = |key: &str, value: &str| field(line, key) == Some(value);
            is("transition", "1") && is("morph", "0") && is("renderedOnce", "1")
        };
        let settled = wait(15.0, || self.line("active=1").ok().filter(still));
        ensure(settled.is_some(), "the room never settled")
    }
    /// Opens a window and gives its name.
    fn start(&mut self, window: &Window) -> Fallible<String> {
        let program = window.program;
        let name = format!("spawn-{program}-{}", self.session.windows().len());
        let card = program == "card";
        let kind = if card { "title" } else { "class" };
        let size = match window.size {
            Some([w, h]) => format!("{w} {h}"),
            None => usual_size()?.into(),
        };
        let of = format!("match={{{kind}='^{name}$'}}");
        // Nothing of the desktop is drawn over the card.
        self.session.eval(&format!("hl.window_rule({{name='{name}',{of},float=true,center=true,tag='+hyprglass_disabled',size='{size}'}})"))?;
        self.session.eval(&format!(
            "pcall(hl.window_rule,{{name='{name}-bars',{of},['hyprbars:no_bar']=true}})"
        ))?;
        let home = tempfile::tempdir_in(&self.session.out)?.keep();
        let mut start = self.session.command("sh");
        start.arg(repo().join("tests/fixtures/hypr3d-retina/window.sh"));
        start.args([program, &name]).arg(home);
        start.args(window.size.unwrap_or_default().map(|v| v.to_string()));
        let hex = |[r, g, b]: Colour| format!("#{r:02x}{g:02x}{b:02x}");
        start.args(window.markers.map(hex));
        start.args(window.fixed.then_some("fixed"));
        self.windows.push(self.session.start(&name, &mut start)?);
        let there = || self.session.window(&name).filter(|w| w["mapped"] == true);
        let there = wait(45.0, there);
        there.ok_or_else(|| format!("no window {name}: {}", self.session.log(&name)))?;
        Ok(name)
    }
    fn shot(&self) -> Fallible<Picture> {
        let scale = self.monitor().ok_or("no output")?["scale"].to_string();
        let file = self.session.out.join("shot.ppm");
        let mut grim = self.session.command("grim");
        grim.args(["-t", "ppm", "-s", &scale, "-o", self.output]);
        let done = grim.arg(&file).output()?;
        ensure(done.status.success(), String::from_utf8_lossy(&done.stderr))?;
        Picture::read(&fs::read(&file)?)
    }
    /// Looks until the window holds still and passes, or says why it did not.
    fn seen(&self, window: &Window, judge: impl Fn(&Seen) -> Check) -> Fallible<Seen> {
        let (mut before, mut why) = (None::<Seen>, String::from("it kept moving"));
        let passed = wait(12.0, || {
            let picture = self.shot();
            let now = picture.and_then(|picture| Seen::look(&picture, window.markers, window));
            let now = now.map_err(|e| why = e.to_string()).ok()?;
            let old = before.replace(now.clone())?;
            let judged = judge(&now).map_err(|e| why = format!("{e} in {now:?}"));
            near("", now.centre, old.centre, 0.2).ok()?;
            near("", now.far, old.far, 0.2).ok()?;
            judged.ok().map(|_| now)
        });
        let line = || self.line("spawn:").unwrap_or_default();
        passed.ok_or_else(|| format!("{why}; {}", line()).into())
    }
    /// A window's size with its decorations, from the room's own list.
    fn decorated(&self, own: Pair) -> Fallible<Pair> {
        let scale = figure(&self.line("spawn:")?, "scale")?;
        let status = self.status()?;
        let mut drawn = status.lines().rev().filter_map(|line| {
            let (w, h) = field(line, "size3d")?.split_once('x')?;
            let of = |v: &str| Some(v.parse::<f64>().ok()? * 100.0 / scale);
            Some([of(w)?, of(h)?])
        });
        let near = |i: usize, size: &Pair| (-1.0..=80.0).contains(&(size[i] - own[i]));
        let ours = drawn.find(|size| near(0, size) && near(1, size));
        let size = ours.ok_or("the room does not list the window")?;
        // The status rounds.
        let exact = |i: usize| (size[i] - own[i] < 0.5).then_some(own[i]);
        Ok(from_fn(|i| exact(i).unwrap_or(size[i])))
    }
}
/// The size the desktop gives a new window: an expression of its placement rule.
fn usual_size() -> Fallible<&'static str> {
    let rule = regex::Regex::new(r#"\["name"\] = "mios-placement",.*?\["size"\] = "([^"]+)""#)?;
    let found = rule.captures(text("usr/share/mios/hyprland/hyprland.lua"));
    let size = found.and_then(|found| found.get(1));
    Ok(size.ok_or("no placement rule")?.as_str())
}

/// A window that was open before the room: as large and where it was, or shrunk into the spawn box if larger.
/// With the policy off, the control, it is at the plugin's own size.
fn enters(
    desk: &mut Desk,
    output: Output,
    mut window: Window,
    changes: &str,
    policy: bool,
) -> Check {
    let room = desk.fresh(output, changes, policy)?;
    let card = window.program == "card";
    if let (false, true, Some(size)) = (policy, card, window.size) {
        // Small enough to stay on screen at that size.
        let part = 0.8 * room.share("fit_box", size.map(|v| v * room.stock()));
        window.size = Some(size.map(|v| (v * part).floor()));
    }
    let name = desk.start(&window)?;
    let flat = desk.seen(&window, |s| s.reads_like(s))?;
    if card {
        near("centre on the desktop", flat.centre, room.centre(), 1.5)?;
    }
    let place = desk.session.place(&name).ok_or("the window is gone")?;
    let size = [place[2], place[3]];
    desk.enter()?;
    let m = match policy {
        true => room.share("spawn_box", desk.decorated(size)?).max(0.2),
        false => room.stock(),
    };
    let (by, off) = match (card, policy) {
        (true, _) => (0.003, 1.5),
        (_, policy) => (if policy { 0.004 } else { 0.01 }, 2.0),
    };
    let seen = desk.seen(&window, |s| near("M", [s.m(flat.far)[0]], [m], by))?;
    let line = desk.line("spawn:")?;
    let told = [Room::unplanned, Room::planned][usize::from(policy)];
    told(&room, &line)?;
    let now = desk.session.place(&name).ok_or("the window is gone")?;
    ensure(now[2..] == size, "the room resized it")?;
    // The window's edges on screen, from the marker in it.
    let monitor = desk.monitor().ok_or("no output")?;
    let origin = ["x", "y"].map(|key| monitor[key].as_f64().unwrap());
    let edge = |i: usize| {
        let (axis, far) = (i % 2, if i > 1 { size[i % 2] } else { 0.0 });
        let at = (place[axis] + far - origin[axis]) * room.scale;
        seen.first[axis] + (at - flat.first[axis]) * m
    };
    let kept = room.holds(from_fn(edge)) && seen.whole(room.pixels());
    let oversized = window.size == Some(output.6);
    let whole = format!("{seen:?}");
    if !policy {
        let wrong = (m - 1.0).abs() > 0.05 && !(oversized && kept);
        ensure(wrong, format!("the control passes: {whole}"))?;
        return seen.reads_unlike(&flat);
    }
    near("M", seen.m(flat.far), [m, m], by)?;
    near("centre", seen.centre, room.shown(flat.centre, m), off)?;
    ensure(kept, format!("cut or outside the work area: {whole}"))?;
    if oversized {
        return ensure(m < 1.0, "it is not oversized");
    }
    near("a usual window's M", [m], [1.0], 0.0)?;
    let sharp = window.program == "terminal" || seen.grating >= 0.9 * flat.grating;
    ensure(sharp, format!("contrast was {}: {whole}", flat.grating))?;
    seen.reads_like(&flat)
}
/// A usual and an oversized window of a program on these outputs, with the policy on and off.
fn all_enter(program: &'static str, programs: &[&str], path: &str, outputs: usize) -> Check {
    let mut desk = Desk::open(OUTPUT, programs, &[path])?;
    for output in &OUTPUTS[..outputs] {
        let usual = (program == "card").then_some(output.5);
        for (size, policy) in [
            (usual, true),
            (Some(output.6), true),
            (usual, false),
            (Some(output.6), false),
        ] {
            let window = window(program, size);
            let done = enters(&mut desk, *output, window, STEADY, policy);
            done.map_err(|e| format!("{}, {size:?}, policy {policy}: {e}", output.0))?;
        }
    }
    desk.session.close()
}
/// A window that opens while the room is open, and what the room then does with a second one.
fn opens_in_room(desk: &mut Desk, output: Output, name: &str) -> Check {
    let (ask, cascade) = match name {
        "cascade" => (output.5, 32.0),
        "no cascade" => (output.5, 0.0),
        _ => (output.6, 32.0),
    };
    let changes = format!("{STEADY} spawn.cascade_px={cascade}");
    let room = desk.fresh(output, &changes, true)?;
    let mut window = window("card", Some(ask));
    window.fixed = name == "refuses";
    window.least = (21.0 * room.scale) as usize;
    desk.enter()?;
    let first = desk.start(&window)?;
    let most = room.pair("fit_box");
    let (m, size, by, off) = match window.fixed {
        true => (room.share("fit_box", ask), ask, 0.004, 2.0),
        false => (1.0, from_fn(|i| ask[i].min(most[i])), 0.003, 1.5),
    };
    let flat = [240.0, 180.0].map(|v| v * room.scale);
    let at = |s: &Seen, centre: Pair| {
        near("M", s.m(flat), [m, m], by)?;
        near("centre", s.centre, centre, off)
    };
    let seen = desk.seen(&window, |s| at(s, room.shown(room.centre(), m)))?;
    let [_, _, w, h] = desk.session.place(&first).ok_or("the window is gone")?;
    near("size", [w, h], size, 0.0)?;
    if window.fixed {
        // Pushed back until all of it fits.
        let line = desk.line("spawn:")?;
        let fits = (0..2).all(|i| size[i] * seen.m(flat)[i] <= most[i] + 2.0);
        return ensure(fits && field(&line, "pushed") == Some("1"), line);
    }
    // It steps aside, unless it fills the work area.
    let room_left = (0..2).all(|i| most[i] - size[i] > 32.0);
    let step = if room_left { cascade * room.scale } else { 0.0 };
    window.markers = [GREEN, MAGENTA];
    desk.start(&window)?;
    let next = seen.centre.map(|v| v + step);
    desk.seen(&window, |s| at(s, next)).map(drop)
}
/// The toggle with the shipped settings and with the policy off, by the plugin's own numbers.
fn toggles(desk: &mut Desk, output: Output) -> Check {
    let room = desk.fresh(output, "", true)?;
    desk.start(&window("card", Some([300.0, 300.0])))?;
    desk.enter()?;
    room.planned(&desk.line("spawn:")?)?;
    let slab = wait(5.0, || slabs(&desk.status().ok()?).ok());
    slab.map_or_else(|| slabs(&desk.status()?), Ok)?;
    let line = desk.line("pacing:")?;
    let paced = setting(&["desktop", "framerate", "enabled"]).as_bool() != Some(true)
        || figure(&line, "glass_fps")? > 0.0 && figure(&line, "live_fps")? > 0.0;
    ensure(paced, line)?;
    desk.session.toggle_room()?;
    ensure(!desk.active(), "the toggle did not close the room")?;
    let room = desk.fresh(output, "", false)?;
    desk.enter()?;
    room.unplanned(&desk.line("spawn:")?)
}

/// A picture of a card 600x400 at M = `m`, its left top corner here.
fn drawn(x: f64, y: f64, m: f64) -> Picture {
    let (white, black) = ([255; 3], [0; 3]);
    let mut boxes = vec![([0, 0, 600, 400], white)];
    boxes.extend([([160, 90, 200, 130], RED), ([400, 270, 440, 310], BLUE)]);
    boxes.extend([([0, 0, 20, 20], YELLOW), ([580, 0, 600, 20], CYAN)]);
    boxes.extend([([0, 380, 20, 400], MAGENTA), ([580, 380, 600, 400], GREEN)]);
    boxes.extend([145, 175, 203].map(|top| ([162, top, 280, top + 10], black)));
    boxes.extend((0..60).map(|i| ([210 + 2 * i, 90, 211 + 2 * i, 130], black)));
    let at = |edge: u16, from: f64| (from + f64::from(edge) * m).round() as usize;
    let place = |[l, t, r, b]: [u16; 4]| [at(l, x), at(t, y), at(r, x), at(b, y)];
    let boxes = boxes.into_iter().map(|(edges, one)| (place(edges), one));
    painted(1000, 700, &boxes.collect::<Vec<_>>())
}
fn painted(width: usize, height: usize, boxes: &[([usize; 4], Colour)]) -> Picture {
    let mut bytes = format!("P6\n{width} {height}\n255\n").into_bytes();
    let from = bytes.len();
    bytes.resize(from + width * height * 3, 60);
    for ([left, top, right, bottom], colour) in boxes {
        for y in *top..*bottom.min(&height) {
            for x in *left..*right.min(&width) {
                bytes[from + (y * width + x) * 3..][..3].copy_from_slice(colour);
            }
        }
    }
    Picture::read(&bytes).unwrap()
}

pub const CASES: &[Case] = &[
    ("the plugin's numbers are told from another plan's", || {
        let plan = json!({"outputs": [{"logical": [1920, 1080], "window_scale": 0.0649, "spawn_distance": 0.55, "stock_magnification": 0.8476,
            "fit_box": [1904, 948], "spawn_box": [960, 692], "plugin_keys": {"safe_top": 44, "safe_bottom": 72}}]});
        let room = Room::new(&plan.to_string(), &json!({"scale": 1.0}))?;
        let line = "spawn: exact=1 scale=0.0649 d=0.55 M=1 fit=resize area=8,52,1904x948 spawnBox=960x692 pushed=0";
        room.planned(line)?;
        for old in ["exact=1", "0.0649", "0.55", "1904x", "960x", "resize"] {
            assert!(room.planned(&line.replace(old, "2")).is_err(), "{old}");
        }
        let stock = "spawn: exact=0 scale=0.5 M=0.8476 fit=off";
        room.unplanned(stock)?;
        assert!(room.unplanned(line).is_err());
        assert!(room.unplanned(&stock.replace("0.8476", "1")).is_err());
        assert!(room.unplanned(&stock.replace("=0.5", "=0.0767")).is_err());
        let share = |size: Pair| room.share("spawn_box", size);
        assert_eq!([share([900.0, 560.0]), share([2400.0, 1400.0])], [1.0, 0.4]);
        assert_eq!(room.centre(), [960.0, 526.0]);
        assert_eq!(room.shown(room.centre(), 0.5), [960.0, 533.0]);
        assert!(room.holds([8.0, 52.0, 1912.0, 1000.0]));
        assert!(!room.holds([8.0, 40.0, 1912.0, 1000.0]));
        let status = |slots| format!(" depth=0.002\npacing: glassSlots={slots}\n depth=0.008\n");
        slabs(&status(4))?;
        for bad in [&status(5), &status(4).replace("0.008", "0.05"), ""] {
            assert!(slabs(bad).is_err(), "{bad}");
        }
        Ok(())
    }),
    ("a picture tells a window's size, text and detail", || {
        let card = window("card", None);
        let look = |x: f64, y: f64, m: f64| Seen::look(&drawn(x, y, m), card.markers, &card);
        let flat = look(200.0, 150.0, 1.0)?;
        assert_eq!([flat.far, flat.centre], [[240.0, 180.0], [500.0, 350.0]]);
        assert!(flat.ink == [10.0; 3] && flat.grating > 0.9 && flat.whole([1000.0, 700.0]));
        flat.reads_like(&flat)?;
        assert!(flat.reads_unlike(&flat).is_err());
        let far = look(300.0, 200.0, 0.85)?;
        near("M", far.m(flat.far), [0.85, 0.85], 0.003)?;
        assert!(far.reads_like(&flat).is_err());
        far.reads_unlike(&flat)?;
        let half = look(350.0, 250.0, 0.5)?;
        assert_eq!(half.edges, [350.0, 250.0, 650.0, 450.0].map(Some));
        // As small as the spawn box makes an oversized window.
        assert!(look(350.6, 250.6, 0.37)?.whole([1000.0, 700.0]));
        for x in [410.0, 500.0] {
            assert!(!look(x, 150.0, 1.0)?.whole([1000.0, 700.0]), "{x}");
        }
        assert!(look(700.0, 150.0, 1.0).is_err());
        let line = painted(90, 90, &[([0, 40, 90, 43], RED)]);
        assert!(marker(&line, RED, 5).is_none() && contrast(&line, 10.0, 80.0, 5.0) < 0.1);
        let corners = drawn(0.0, 0.0, 1.0);
        assert!(marker(&corners, GREEN, 5).is_some() && marker(&corners, GREEN, 21).is_none());
        // A crosshair, a dock and status text: all dim, then each one bright.
        let places = [
            [950, 530, 970, 550],
            [700, 1015, 1200, 1055],
            [800, 10, 1100, 30],
        ];
        let shown = |lit: usize| {
            let grey = |i: usize| if i == lit { [255; 3] } else { [90; 3] };
            let boxes: [_; 3] = from_fn(|i| (places[i], grey(i)));
            bright(&painted(1920, 1080, &boxes))
        };
        assert!(clean(shown(3)));
        for lit in 0..3 {
            assert!(!clean(shown(lit)) && shown(lit)[lit] > 250.0);
        }
        Ok(())
    }),
    ("open windows enter the 3D room at their flat size", || {
        all_enter("card", &["grim"], QML, 4)
    }),
    ("the terminal enters the 3D room at its flat size", || {
        all_enter("terminal", &["grim", "alacritty", "bash"], ALACRITTY, 3)
    }),
    ("the browser enters the 3D room at its flat size", || {
        all_enter("browser", &["grim", "unshare"], BROWSER, 3)
    }),
    ("new windows fit into the 3D room and step aside", || {
        let mut desk = Desk::open(OUTPUT, &["grim"], &[QML])?;
        for output in OUTPUTS {
            for name in ["cascade", "no cascade", "is resized", "refuses"] {
                let told = |e| format!("{}, {name}: {e}", output.0);
                opens_in_room(&mut desk, output, name).map_err(told)?;
            }
        }
        desk.session.close()
    }),
    ("the shipped reading distance shows the flat size", || {
        let mut desk = Desk::open(OUTPUT, &["grim"], &[QML])?;
        let usual = window("card", Some(OUTPUTS[0].5));
        enters(&mut desk, OUTPUTS[0], usual, LEVEL, true)?;
        desk.session.close()
    }),
    ("the 3D room toggle sends the plan of its output", || {
        let mut desk = Desk::open(OUTPUT, &[], &[QML])?;
        for output in OUTPUTS {
            toggles(&mut desk, output).map_err(|e| format!("{}: {e}", output.0))?;
        }
        desk.session.close()?;
        // The session's own output, scaled down in its small window.
        let mut desk = Desk::open("", &[], &[QML])?;
        toggles(&mut desk, OUTPUTS[0]).map_err(|e| format!("picture in picture: {e}"))?;
        desk.session.close()
    }),
    ("a window in the 3D room keeps one-pixel detail", || {
        let mut desk = Desk::open(OUTPUT, &["grim"], &[QML])?;
        // An odd size puts the texels half a pixel off the output's grid until the snap moves them.
        for (change, scale, odd, contrast) in [
            ("config.render.texel_sharp=true", 2, 0.0, 0.9..=1.0),
            ("config.render.texel_sharp=false", 2, 0.0, 0.4..=0.6),
            ("spawn.pixel_snap=true", 1, 1.0, 0.9..=1.0),
            ("spawn.pixel_snap=false", 1, 1.0, 0.0..=0.1),
        ] {
            desk.fresh(OUTPUTS[0], &format!("{STEADY} {change}"), true)?;
            desk.enter()?;
            let render = format!("{{render={{scale={scale}}}}}");
            let render = format!("hl.plugin.hypr3d.config({render})");
            desk.session.eval(&render)?;
            let window = window("card", Some([900.0 + odd, 560.0 + odd]));
            desk.start(&window)?;
            let judge = |s: &Seen| ensure(contrast.contains(&s.grating), "wrong contrast");
            let seen = desk.seen(&window, judge);
            seen.map_err(|e| format!("{change}: {e}"))?;
        }
        desk.session.close()
    }),
    ("stills show the 3D room without crosshair and bars", || {
        let mut desk = Desk::open(OUTPUT, &["grim", "alacritty"], &[])?;
        for stills in [true, false] {
            let changes = format!("config.render.stills={stills}");
            desk.fresh(OUTPUTS[0], &changes, true)?;
            // Nothing bright behind the crosshair.
            desk.start(&window("dark", Some([900.0, 560.0])))?;
            desk.enter()?;
            let mut peaks = [0.0; 3];
            let good = wait(8.0, || {
                peaks = bright(&desk.shot().ok()?);
                let shows = peaks[0] >= 240.0 && peaks[1] >= 200.0;
                (if stills { clean(peaks) } else { shows }).then_some(())
            });
            let told = format!("stills {stills}: crosshair, dock and island at {peaks:?}");
            ensure(good.is_some(), told)?;
        }
        desk.session.close()
    }),
    ("the Hypr3D patches build on their upstream source", builds),
];

/// The patches in the order of the settings, on the held revision of the upstream source.
fn builds() -> Check {
    needs(&["git", "g++"])?;
    let hypr3d = |path: &[&str]| setting(&[&["desktop", "hyprland", "hypr3d"], path].concat());
    let repository = hypr3d(&["source_repository"]).as_str().unwrap();
    let online = std::env::var("MIOS_TEST_ONLINE").as_deref() == Ok("1");
    let own = std::env::var("MIOS_H3D_UPSTREAM").unwrap_or_default();
    if own.is_empty() && !online {
        return skip("needs MIOS_H3D_UPSTREAM, a Hypr3D checkout, or MIOS_TEST_ONLINE=1");
    }
    let dir = tempfile::tempdir()?;
    // Not `run`: a clone may need the caller's proxy settings.
    let git = |args: &[&str]| -> Fallible<String> {
        let mut git = Command::new("git");
        git.args(["-c", "safe.directory=*"]).args(args);
        let done = git.current_dir(dir.path()).output()?;
        let told = String::from_utf8_lossy(&done.stderr);
        ensure(done.status.success(), format!("git {args:?}: {told}"))?;
        Ok(String::from_utf8_lossy(&done.stdout).trim().into())
    };
    let from = if own.is_empty() { repository } else { &own };
    git(&["clone", "-q", from, "."])?;
    if online {
        let latest = git(&["ls-remote", repository, "HEAD"])?;
        let ours = git(&["rev-parse", "HEAD"])?;
        assert!(latest.starts_with(&ours), "{ours} is not {latest}");
    }
    let held = hypr3d(&["compatibility", "revision"]).as_str().unwrap();
    if git(&["cat-file", "-e", held]).is_err() {
        git(&["fetch", "-q", "--depth=1", "origin", held])?;
    }
    git(&["checkout", "-q", held])?;
    let apply = |patch: &str| git(&["apply", repo().join(patch).to_str().unwrap()]);
    let named = |name: &str| format!("usr/share/mios/hyprland/patches/hypr3d-mios-{name}.patch");
    let [retina, turned] = ["retina-spawn", "transform"].map(named);
    assert!(apply(&retina).is_err(), "it needs no patch before it");
    for patch in hypr3d(&["patches"]).as_array().unwrap() {
        let patch = patch.as_str().unwrap();
        let early = patch == retina && apply(&turned).is_ok();
        assert!(!early, "transform applies without retina-spawn");
        apply(patch)?;
    }
    let main = fs::read_to_string(dir.path().join("src/main.cpp"))?;
    for key in "BOOL pixel_exact, BOOL pixel_snap, BOOL texel_sharp, NUM fit_margin, NUM cascade, NUM min_magnification, STRING fit".split(", ") {
        let (kind, key) = key.split_once(' ').unwrap();
        has(&main, &[&format!("SET_{kind}(idx, \"{key}\"")])?;
    }
    let turned = "ROOM_MON ? static_cast<int>(ROOM_MON->m_transform) : 0";
    has(
        &main,
        &["\"max_fps\"", "\"glass_fps\"", "\"live_fps\"", turned],
    )?;
    // The build stops when upstream changes a constant that mios-gen repeats.
    let guard = r#"static_assert\(kFovDeg == 65\.0f && World3D::LOGICAL_PX_PER_UNIT == 100\.0f,\s*"[^"]*"\);"#;
    let guard = regex::Regex::new(guard)?.find(&main);
    let guard = guard.ok_or("no static_assert")?.as_str();
    let (scene, world) = ("src/Render/GLScene.hpp", "src/World/World3D.hpp");
    let guard = format!(
        "#include \"../{scene}\"\n#include \"../{world}\"\nnamespace H3D {{\n{guard}\n}}\n"
    );
    write(&dir.path().join("src/guard.cpp"), &guard);
    let compile = || {
        let flags = ["-std=c++23", "-fsyntax-only", "-Isrc", "src/guard.cpp"];
        run("g++").args(flags).dir(dir.path())
    };
    compile().ok()?;
    for (file, old, new) in [
        (scene, "kFovDeg = 65.0f", "kFovDeg = 60.0f"),
        (world, "PX_PER_UNIT = 100.0f", "PX_PER_UNIT = 128.0f"),
    ] {
        let file = dir.path().join(file);
        let whole = fs::read_to_string(&file)?;
        assert_eq!(whole.matches(old).count(), 1, "{old}");
        write(&file, &whole.replace(old, new));
        compile().refused("hypr3d-mios-retina-spawn")?;
        write(&file, &whole);
    }
    Ok(())
}
