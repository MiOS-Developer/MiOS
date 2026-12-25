// AI-hint: Live tests of the 3D room on screen: keyboard focus, room verbs, edges, glass, wallpaper and cost, each judged by a small function that made-up data proves here.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tests/fixtures/hypr3d-room, usr/share/mios/hyprland/patches/hypr3d-mios-edge-quality.patch, usr/share/mios/hyprland/patches/hypr3d-mios-ssaa.patch, usr/share/mios/hyprland/patches/hypr3d-mios-input-transitions.patch, usr/share/mios/hyprland/patches/hypr3d-mios-room-input.patch
use super::*;
use std::ops::Range;

const QML: &str = "/usr/lib64/qt6/bin/qml";
const DESK: &str = "HEADLESS-DESK";
const SHIPPED: &str = "scale=2, msaa=4, sharpen=0.25";
/// Sixteen samples per pixel and nothing else.
const REFERENCE: &str = "scale=4, msaa=0, sharpen=0";
/// Metres to a window drawn at half scale, for one window pixel per output pixel.
const HEAD_ON: f64 = 4.238;

fn verdict(good: bool, seen: String) -> Check {
    if good {
        return Ok(());
    }
    Err(seen.into())
}
fn within(seconds: f64, holds: impl Fn() -> bool) -> bool {
    wait(seconds, || holds().then_some(())).is_some()
}
fn grid(xs: Range<i32>, ys: Range<i32>) -> impl Iterator<Item = (i32, i32)> {
    ys.flat_map(move |y| xs.clone().map(move |x| (x, y)))
}
fn mean(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut sum, mut count) = (0.0, 0);
    for value in values {
        (sum, count) = (sum + value, count + 1);
    }
    sum / f64::from(count.max(1))
}
fn median(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut values: Vec<f64> = values.into_iter().collect();
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}
fn share(holds: impl IntoIterator<Item = bool>) -> f64 {
    mean(holds.into_iter().map(|h| f64::from(u8::from(h))))
}

/// The brightness of every pixel of a 1920x1080 picture, 0 to 1. The page is at 260,90 and 1400x900.
struct Gray(Vec<f64>);
fn light(rgb: [f64; 3]) -> f64 {
    (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]) / 255.0
}
impl Gray {
    fn of(picture: &Picture) -> Gray {
        assert_eq!((picture.width, picture.height), (1920, 1080));
        Gray(picture.pixels().map(|p| light(p.map(f64::from))).collect())
    }
    fn at(&self, (x, y): (i32, i32)) -> f64 {
        self.0[(y * 1920 + x) as usize]
    }
}
/// Outside the page's round corners there is only the wall: no square wedge, no halo.
fn clean_corners(g: &Gray, radius: f64) -> Check {
    for (corner, down) in [(90, 1), (989, -1)] {
        let average = |wanted: &dyn Fn(f64, f64) -> bool| {
            let spots = grid(-90..radius as i32, -90..radius as i32);
            let spots = spots.filter(|(x, y)| wanted(f64::from(*x), f64::from(*y)));
            mean(spots.map(|(x, y)| g.at((260 + x, corner + down * y))))
        };
        let (near, middle) = (|d| (-12.0..=-2.0).contains(&d), radius - 0.5);
        let past = |x: f64, y: f64| (middle - x).hypot(middle - y) > radius + 2.0;
        let wedge = average(&|x, y| x >= 1.0 && y >= 1.0 && past(x, y));
        let band = average(&|x, y| near(x) && y >= -12.0 || near(y) && x >= -12.0);
        let wall = average(&|x, y| x < -60.0 && y < -60.0);
        let off = wedge.max(band).max(wall) - wedge.min(band).min(wall);
        let seen = format!("corner {corner}: {wedge:.4} {band:.4} {wall:.4}");
        verdict(off < 0.004, seen)?;
    }
    Ok(())
}
/// The six strongest thin lines between two columns: the row at the first one, and the slope.
fn rules(g: &Gray, columns: &Range<i32>) -> Vec<(f64, f64)> {
    let peaks = |x: i32| {
        let ground = |y| median((y - 8..y - 3).chain(y + 4..y + 9).map(|y| g.at((x, y))));
        let rows = (608..1067).map(|y| ((g.at((x, y)) - ground(y)).abs(), y));
        let mut rows: Vec<(f64, i32)> = rows.collect();
        rows.sort_by(|a, b| b.partial_cmp(a).unwrap());
        let mut chosen: Vec<i32> = Vec::new();
        for (_, y) in rows {
            if chosen.len() < 6 && chosen.iter().all(|c| (y - c).abs() > 6) {
                chosen.push(y);
            }
        }
        chosen.sort_unstable();
        chosen
    };
    let ends = peaks(columns.start).into_iter().zip(peaks(columns.end));
    let line = |(a, b)| (f64::from(a), f64::from(b - a) / columns.len() as f64);
    ends.map(line).collect()
}
/// A line's contrast along its length: the average, the variation, and the share of gaps.
fn along(g: &Gray, columns: &Range<i32>, line: (f64, f64)) -> [f64; 3] {
    let contrast = columns.clone().map(|x| {
        let y = (line.0 + line.1 * f64::from(x - columns.start)).round() as i32;
        let ground = mean([-7, -6, -5, 5, 6, 7].map(|d| g.at((x, y + d))));
        (-2..3).map(|d| (g.at((x, y + d)) - ground).abs()).sum()
    });
    let contrast: Vec<f64> = contrast.collect();
    let average = mean(contrast.clone());
    let spread = mean(contrast.iter().map(|c| (c - average).powi(2))).sqrt();
    let half = median(contrast.clone()) / 2.0;
    let gaps = share(contrast.iter().map(|c| *c < half));
    [average, spread / average.max(1e-6), gaps]
}
/// One pixel rules are as unbroken as with sixteen samples per pixel.
fn unbroken_rules(new: &Gray, reference: &Gray, columns: Range<i32>) -> Check {
    let both = |line| [reference, new].map(|g| along(g, &columns, line));
    let lines = rules(reference, &columns).into_iter().map(both);
    let lines: Vec<_> = lines.filter(|[exact, _]| exact[0] >= 0.1).collect();
    let whole = || lines.iter().filter(|[exact, _]| exact[2] == 0.0);
    let [exact, varies] = [0, 1].map(|which| mean(whole().map(|l| l[which][1])));
    let gapless = lines.iter().all(|[r, n]| n[2] <= r[2] + 0.03);
    let good = lines.len() >= 3 && whole().count() >= 2 && varies < exact + 0.03 && gapless;
    let seen = format!("rules vary {varies:.3}, not {exact:.3}: {lines:.3?}");
    verdict(good, seen)
}
/// Round the page's white dots and white text it is no darker than on the desktop.
fn no_halos(room: &Gray, flat: &Gray) -> Check {
    for (what, xs, ys) in [("dots", 1015..1270, 705..795), ("text", 340..780, 708..798)] {
        let look = |g: &Gray| {
            let ground = median(grid(xs.clone(), ys.clone()).map(|p| g.at(p)));
            let white = |p| g.at(p) > ground + 0.3;
            let near = |(x, y): (i32, i32)| grid(x - 2..x + 3, y - 2..y + 3).any(white);
            let ring = grid(xs.clone(), ys.clone()).filter(|p| !white(*p) && near(*p));
            let ring: Vec<f64> = ring.map(|p| ground - g.at(p)).collect();
            assert!(!ring.is_empty(), "no white {what} on the page");
            let dark = share(ring.iter().map(|d| *d > (ground * 0.05).min(0.03)));
            (mean(ring.iter().map(|d| d.max(0.0))) / ground, dark)
        };
        let (new, old) = (look(room), look(flat));
        let good = new.0 < old.0 + 0.015 && new.1 < 0.01;
        let seen = format!("dark rings round {what}: {new:?}, flat {old:?}");
        verdict(good, seen)?;
    }
    Ok(())
}
/// The empty part of the page has the light and the saturation it has on the flat desktop.
fn same_glass(room: &Picture, flat: &Picture) -> Check {
    let look = |picture: &Picture| {
        let [r, g, b] = picture.part(960, 230, 600, 140).mean();
        let high = r.max(g).max(b);
        (light([r, g, b]), (high - r.min(g).min(b)) / high.max(1e-6))
    };
    let (new, old) = (look(room), look(flat));
    let good = (new.0 - old.0).abs() / old.0 < 0.10 && (new.1 - old.1).abs() < 0.06;
    let seen = format!("light and saturation {new:.3?}, flat {old:.3?}");
    verdict(good, seen)
}
/// A pane blurs the text of the window behind it as on the flat desktop.
fn same_frost(room: &Gray, flat: &Gray) -> Check {
    let detail = |g: &Gray, columns: Range<i32>| {
        let spots = grid(columns.start + 1..columns.end - 1, 331..779);
        mean(spots.map(|(x, y)| {
            let sides = [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)];
            (4.0 * g.at((x, y)) - sides.map(|p| g.at(p)).iter().sum::<f64>()).abs()
        }))
    };
    // Behind the pane's empty right part, and left of the pane.
    let look = |g| (detail(g, 840..1370), detail(g, 290..490));
    let (new, old) = (look(room), look(flat));
    let (through, relative) = (new.0 / old.0, new.0 / new.1 / (old.0 / old.1));
    let good = (through - 1.0).abs() < 0.30 && relative < 1.7;
    let seen = format!("detail through the pane: {through:.2} of flat, {relative:.2}");
    verdict(good, seen)
}
/// Drawing at twice the size takes the stair steps out of window edges; the single size must show them.
fn smoother(single: &Gray, double: &Gray, exact: &Gray) -> Check {
    let step = |a, b| (exact.at(a) - exact.at(b)).abs() * 0.5 > 0.04;
    let steep = |&(x, y): &(i32, i32)| step((x + 1, y), (x - 1, y)) || step((x, y + 1), (x, y - 1));
    let spots: Vec<(i32, i32)> = grid(1..1399, 301..1079).filter(steep).collect();
    let look = |g: &Gray| {
        let off = || spots.iter().map(|p| (g.at(*p) - exact.at(*p)).abs());
        let wrong = off().filter(|e| *e >= 20.0 / 255.0).count();
        (wrong as f64, mean(off().map(|e| e * e)).sqrt())
    };
    let (one, two) = (look(single), look(double));
    let good = one.0 > 50.0 && two.0 < one.0 * 0.4 && two.1 < one.1 * 0.9;
    let seen = format!("wrong pixels and error {one:.3?}, doubled {two:.3?}");
    verdict(good, seen)
}
/// How alike a circle of values is to itself a quarter turn on: 1 is the same.
fn quarter(circle: &[f64]) -> f64 {
    let (all, middle) = (circle.len(), mean(circle.iter().copied()));
    let with = |shift: usize| {
        let pair = |i: usize| (circle[i] - middle) * (circle[(i + shift) % all] - middle);
        (0..all).map(pair).sum::<f64>()
    };
    with(all / 4) / with(0).max(1e-12)
}
/// The place of the mirrored wallpaper seen at this yaw: its middle ahead, an edge at either side.
fn mirrored(yaw: usize) -> f64 {
    let t = ((yaw + 90) % 360) as f64 / 180.0;
    1.0 - (1.0 - t).abs()
}
/// The wallpaper goes round the horizon once, mirrored behind, with no seam.
fn wraps_once(ahead: &[f64], strip: &[f64]) -> Check {
    let (count, again) = (ahead.len(), quarter(strip));
    let most = |far: &dyn Fn(usize) -> f64| (0..count).map(far).fold(0.0, f64::max);
    let far = most(&|i| (ahead[i] - mirrored(i * 360 / count)).abs());
    let jump = most(&|i| (ahead[(i + 1) % count] - ahead[i]).abs());
    let good = far < 0.03 && jump <= 2.0 / count as f64 + 0.03 && again < 0.3;
    let seen = format!("off {far:.3}, jump {jump:.3}, quarter {again:.3}");
    verdict(good, seen)
}

fn number(of: &Value, key: &str) -> f64 {
    of[key].as_f64().unwrap_or(f64::NAN)
}
/// Degrees between a direction and the way from one place to another, and the metres between them.
fn angle(look: [f64; 3], from: &Value, to: &Value) -> (f64, f64) {
    let way = ["x", "y", "z"].map(|k| number(to, k) - number(from, k));
    let far = way.iter().map(|c| c * c).sum::<f64>().sqrt();
    let along: f64 = look.iter().zip(way).map(|(a, b)| a * b).sum();
    ((along / far).clamp(-1.0, 1.0).acos().to_degrees(), far)
}
/// How far a window is turned away from the camera, and its distance.
fn off_axis(window: &Value, camera: &Value) -> (f64, f64) {
    let ((s, c), up) = (number(window, "yaw").sin_cos(), number(window, "pitch"));
    angle([s * up.cos(), -up.sin(), c * up.cos()], window, camera)
}
/// How far the camera looks past the middle of a window.
fn aim(camera: &Value, window: &Value) -> f64 {
    let ((s, c), up) = (number(camera, "yaw").sin_cos(), number(camera, "pitch"));
    angle([s * up.cos(), up.sin(), -c * up.cos()], camera, window).0
}
/// A turn that lags behind and then closes bit by bit; a snap has no steps between.
fn eased(degrees: &[f64]) -> bool {
    let peak = degrees.iter().copied().fold(0.0, f64::max);
    let steps = degrees.iter().filter(|d| **d > 1.0 && **d < peak - 1.0);
    peak > 4.0 && steps.count() >= 3
}
fn recentered(before: f64, path: &[f64]) -> bool {
    let steps = path.iter().any(|d| *d > 2.0 && *d < before - 2.0);
    before > 20.0 && steps && path.last().is_some_and(|d| *d < 2.0)
}

/// The shipped settings with the installed room plugin, or that of MIOS_HYPR3D_SO, and its path.
fn plan() -> Fallible<(Plan, String)> {
    Host::here()?;
    let shipped = setting(&["desktop", "hyprland", "hypr3d", "path"]);
    let shipped = shipped.as_str().unwrap().to_string();
    let plugin = std::env::var("MIOS_HYPR3D_SO").unwrap_or(shipped);
    needs_path(&plugin)?;
    let path = format!("{plugin:?}");
    let plan = Plan::default().set("desktop.hyprland.hypr3d", "path", &path);
    Ok((plan, plugin))
}
/// Changes a setting of the room's windows; the next opening of the room reads it.
fn change(s: &Session, key: &str, value: f64) -> Check {
    let file = s.out.join("mios.toml");
    let (settings, rest) = (fs::read_to_string(&file)?, Plan::default());
    let plan = Plan { settings, ..rest };
    let table = "desktop.hyprland.hypr3d.config.windows";
    let plan = plan.set(table, key, &format!("{value:?}"));
    Ok(fs::write(file, plan.settings)?)
}
fn in_room(s: &Session) -> bool {
    let active = "tostring(hl.plugin.hypr3d and hl.plugin.hypr3d.active())";
    s.ask(active).contains("true")
}
fn settled(room: &Value) -> bool {
    room["owns_input"] == true && room["view_morph"] == 0
}
/// Waits for the room to be as wanted.
#[track_caller]
fn room(s: &Session, seconds: f64, wanted: impl Fn(&Value) -> bool) -> Value {
    let found = wait(seconds, || s.room().filter(|room| wanted(room)));
    found.unwrap_or_else(|| panic!("the room is not as wanted: {:?}", s.room()))
}
fn focus(s: &Session, window: &str) -> bool {
    let lua = format!("hl.dispatch(hl.dsp.focus({{window='address:{window}'}}))");
    s.ctl(&["eval", &lua]);
    within(4.0, || s.json("activewindow")["address"] == window)
}
/// What a session must leave alone: the running compositor, the document portal, the user's settings.
fn outside() -> String {
    let look = "pgrep -x Hyprland -o; sha256sum ~/.config/mios/mios.toml 2>/dev/null
grep -c \" $XDG_RUNTIME_DIR/doc .*fuse.portal\" /proc/self/mountinfo";
    let told = Command::new("sh").args(["-c", look]).output().unwrap();
    String::from_utf8(told.stdout).unwrap()
}
fn finish(s: Session, before: String) -> Check {
    let runtime = s.runtime.clone();
    s.close()?;
    assert!(within(15.0, || !runtime.exists()), "it left {runtime:?}");
    assert_eq!(outside(), before);
    Ok(())
}

/// A session with an empty 1920x1080 output for the pictures.
fn desk() -> Fallible<(Session, String)> {
    let (mut plan, plugin) = plan()?;
    needs(&["grim"])?;
    needs_path(QML)?;
    needs_path("/usr/lib64/qt6/qml/org/kde/layershell")?;
    let room = "hyprland.hypr3d.config";
    for (table, key, value) in [
        ("nested", "width", "1920"),
        ("nested", "height", "1080"),
        ("nested", "terminal_argv", "[\"true\"]"),
        ("hyprland.hypr3d.spawn", "enabled", "false"),
        (&format!("{room}.windows"), "window_scale", "0.5"),
        (&format!("{room}.world"), "monitor", "\"HEADLESS-DESK\""),
        (&format!("{room}.world"), "grid", "false"),
        (&format!("{room}.world"), "live_wrap", "\"mirror\""),
        (&format!("{room}.render"), "stills", "true"),
        (&format!("{room}.player"), "flying", "true"),
    ] {
        plan = plan.set(&format!("desktop.{table}"), key, value);
    }
    let s = plan.open()?;
    s.ctl(&["output", "create", "headless", DESK]);
    rate(&s, 60)?;
    let ours = |m: &Value| m["name"] == DESK && m["width"] == 1920 && m["scale"] == 1.0;
    let shown = || s.json("monitors").as_array().unwrap().iter().any(ours);
    assert!(within(10.0, shown), "no 1920x1080 test output");
    s.dispatch("focus({monitor='HEADLESS-DESK'})")?;
    // The cursor hides after a second, in a corner.
    s.eval("hl.config({cursor={inactive_timeout=1}})")?;
    s.dispatch("cursor.move({x=1919,y=3079})")?;
    Ok((s, plugin))
}
fn rate(s: &Session, hz: u32) -> Check {
    let mode = format!("mode='1920x1080@{hz}',position='0x2000',scale=1");
    s.eval(&format!("hl.monitor({{output='{DESK}',{mode}}})"))?;
    pause(1.0);
    Ok(())
}
fn qml(s: &mut Session, file: &str, argument: &str, shell: &str) -> Fallible<u32> {
    let mut command = s.command(QML);
    let file = repo().join("tests/fixtures/hypr3d-room").join(file);
    command.arg(file).args(["--", argument]);
    command.env_remove("QT_QPA_PLATFORMTHEME").envs([
        ("QT_QPA_PLATFORM", "wayland"),
        ("QT_NO_XDG_DESKTOP_PORTAL", "1"),
        ("GSETTINGS_BACKEND", "memory"),
        ("GIO_USE_VFS", "local"),
        ("QT_WAYLAND_DISABLE_WINDOWDECORATION", "1"),
        ("QT_WAYLAND_SHELL_INTEGRATION", shell),
        ("QT_SCALE_FACTOR", "1"),
        ("QT_ENABLE_HIGHDPI_SCALING", "0"),
    ]);
    s.start(&format!("qml-{argument}"), &mut command)
}
/// Paints the wallpaper of the test output.
fn wall(s: &mut Session, colours: &str) -> Fallible<u32> {
    let pid = qml(s, "wall.qml", colours, "layer-shell")?;
    let layers = || s.json("layers")[DESK].to_string();
    let shown = within(20.0, || layers().contains("\"mios-wallpaper\""));
    assert!(shown, "no wallpaper");
    pause(2.5);
    Ok(pid)
}
/// Opens a test window in the middle of the test output.
fn show(s: &mut Session, kind: &str, width: u32, height: u32) -> Fallible<u32> {
    let pid = qml(s, "windows.qml", kind, "xdg-shell")?;
    let title = format!("mios-room-{kind}");
    let window = wait(20.0, || s.window(&title)).ok_or("no test window")?;
    let window = format!("window='address:{}'", window["address"].as_str().unwrap());
    let (x, y) = ((1920 - width) / 2, 2000 + (1080 - height) / 2);
    s.dispatch(&format!("window.float({{action='enable',{window}}})"))?;
    let size = format!("x={width},y={height},exact=true");
    s.dispatch(&format!("window.resize({{{size},{window}}})"))?;
    s.dispatch(&format!("window.move({{x={x},y={y},{window}}})"))?;
    pause(3.0);
    let place = [x, y, width, height].map(f64::from);
    assert_eq!(s.place(&title), Some(place));
    Ok(pid)
}
fn shot(s: &Session, name: &str) -> Fallible<Picture> {
    let file = s.out.join(format!("{name}.ppm"));
    let mut grim = s.command("grim");
    grim.args(["-t", "ppm", "-s", "1", "-o", DESK]).arg(&file);
    assert!(grim.status()?.success(), "no picture {name}");
    Picture::read(&fs::read(file)?)
}
fn config(s: &Session, change: &str) -> Check {
    s.eval(&format!("hl.plugin.hypr3d.config({{{change}}})"))?;
    pause(1.0);
    Ok(())
}
fn look(s: &Session, yaw: i32, pitch: i32) -> Check {
    config(s, &format!("player={{look_yaw={yaw}, look_pitch={pitch}}}"))
}
/// Draws the room this way, checks that its status file says so, and gives the last line of it.
fn render(s: &Session, how: &str) -> Fallible<String> {
    config(s, &format!("render={{{how}}}"))?;
    let files = fs::read_dir(s.runtime.join("private"))?.flatten();
    let mut files = files.map(|file| file.path().display().to_string());
    let file = files.find(|name| name.ends_with("hypr3d-status.txt"));
    let told = fs::read(file.ok_or("the session has no status file of its own")?)?;
    let told = String::from_utf8_lossy(&told).into_owned();
    let last = |kind| told.lines().rfind(|l| l.starts_with(kind)).unwrap_or("");
    let scale = how.split(',').next().unwrap();
    has(last("render:"), &[&format!("{scale} ")])?;
    Ok(format!("{} {}", last("texture:"), last("render:")))
}
/// Opens the room with the windows at this distance. A fresh plugin remembers no earlier places.
fn enter(s: &Session, plugin: &str, distance: f64) -> Check {
    if in_room(s) {
        leave(s)?;
    }
    s.ctl(&["plugin", "unload", plugin]);
    let gone = || s.ask("tostring(hl.plugin.hypr3d)").contains("nil");
    assert!(within(5.0, gone), "the room plugin did not unload");
    change(s, "spawn_distance", distance)?;
    s.toggle_room()?;
    room(s, 10.0, settled);
    pause(2.5);
    render(s, SHIPPED).map(|_| ())
}
fn leave(s: &Session) -> Check {
    s.toggle_room()?;
    pause(1.5);
    Ok(())
}

fn windows() -> Check {
    let (mut s, plugin) = desk()?;
    wall(&mut s, "#9684b0,#9684b0")?;
    let page = show(&mut s, "page", 1400, 900)?;
    let flat = shot(&s, "page-flat")?;
    enter(&s, &plugin, HEAD_ON)?;
    has(&render(&s, SHIPPED)?, &["texture: mip=1 aniso=16"])?;
    let new = shot(&s, "page-room")?;
    let round = setting(&["desktop", "hyprland", "config", "decoration", "rounding"]);
    clean_corners(&Gray::of(&new), round.as_integer().unwrap() as f64)?;
    no_halos(&Gray::of(&new), &Gray::of(&flat))?;
    same_glass(&new, &flat)?;
    config(&s, "glass={brightness=0}")?;
    let black = shot(&s, "page-black-glass")?;
    assert!(same_glass(&black, &flat).is_err(), "black glass passes");
    let plain = format!("{SHIPPED}, texture_supersample=false");
    has(&render(&s, &plain)?, &["texture: mip=0"])?;

    enter(&s, &plugin, 2.0)?;
    // The rules run at 45 to 65 degrees from the viewer in these columns.
    for (yaw, pitch, columns) in [(45, 14, 700..1150), (55, 18, 560..1000)] {
        look(&s, yaw, pitch)?;
        let take = |how, name| -> Fallible<Gray> {
            render(&s, how)?;
            Ok(Gray::of(&shot(&s, &format!("rules-{yaw}-{name}"))?))
        };
        let (exact, new) = (take(REFERENCE, "exact")?, take(SHIPPED, "shipped")?);
        unbroken_rules(&new, &exact, columns)?;
    }
    leave(&s)?;
    s.stop(page);

    show(&mut s, "rear", 1400, 900)?;
    show(&mut s, "front", 900, 560)?;
    let flat = Gray::of(&shot(&s, "stack-flat")?);
    enter(&s, &plugin, HEAD_ON)?;
    same_frost(&Gray::of(&shot(&s, "stack-room")?), &flat)?;
    config(&s, "glass={blur_sigma=0}")?;
    let clear = Gray::of(&shot(&s, "stack-clear-glass")?);
    assert!(same_frost(&clear, &flat).is_err(), "clear glass passes");
    s.close()
}
/// The wallpaper's red, which is its place from left to right, all round the horizon.
fn horizon(s: &Session, wrap: &str) -> Fallible<[Vec<f64>; 2]> {
    config(s, &format!("world={{live_wrap='{wrap}'}}"))?;
    let (mut ahead, mut strip) = (Vec::new(), vec![0.0; 360]);
    let per_tangent = 540.0 / 32.5f64.to_radians().tan();
    for yaw in (0..360).step_by(15) {
        look(s, yaw, 0)?;
        let picture = shot(s, &format!("{wrap}-{yaw}"))?;
        for degrees in -8..8 {
            let x = 960.0 + per_tangent * f64::from(degrees).to_radians().tan();
            let red = picture.part(x.round() as usize, 500, 1, 21).mean()[0] / 255.0;
            strip[(yaw + degrees + 360) as usize % 360] = red;
            if degrees == 0 {
                ahead.push(red);
            }
        }
    }
    Ok([ahead, strip])
}
/// Also reports the frame rates, at 240 Hz so that the GPU sets them.
fn drawing() -> Check {
    let (mut s, plugin) = desk()?;
    let ramp = wall(&mut s, "#000080,#ff0080")?;
    enter(&s, &plugin, 5.0)?;
    let [ahead, strip] = horizon(&s, "mirror")?;
    wraps_once(&ahead, &strip)?;
    let [ahead, strip] = horizon(&s, "repeat")?;
    let repeated = wraps_once(&ahead, &strip);
    assert!(repeated.is_err(), "a repeated wallpaper passes");
    leave(&s)?;
    s.stop(ramp);

    wall(&mut s, "#000000,#000000")?;
    let white = show(&mut s, "white", 1400, 900)?;
    enter(&s, &plugin, 5.0)?;
    look(&s, 25, 10)?;
    let take = |scale: u32, msaa: u32| -> Fallible<Gray> {
        render(&s, &format!("scale={scale}, msaa={msaa}, sharpen=0.25"))?;
        Ok(Gray::of(&shot(&s, &format!("edge-{scale}-{msaa}"))?))
    };
    let exact = take(4, 0)?;
    for msaa in [4, 0] {
        smoother(&take(1, msaa)?, &take(2, msaa)?, &exact)?;
    }
    leave(&s)?;
    s.stop(white);

    rate(&s, 240)?;
    for kind in ["page", "moving"] {
        let window = show(&mut s, kind, 1400, 900)?;
        enter(&s, &plugin, HEAD_ON)?;
        for (scale, msaa) in ["1", "1.5", "2"].into_iter().flat_map(|s| [(s, 4), (s, 0)]) {
            let how = format!("scale={scale}, msaa={msaa}, max_fps=0, glass_fps=0");
            let told = [0; 6].map(|_| render(&s, &how).unwrap());
            let rates = told.map(|l| l.rsplit("fps=").next().unwrap().parse::<f64>().unwrap());
            println!("{kind}, {how}: {:.1} frames a second", median(rates));
            assert!(median(rates) > 0.0);
        }
        leave(&s)?;
        s.stop(window);
    }
    s.close()
}

/// Types into the session's window and reads what its terminal got.
struct Typist {
    s: Session,
    got: PathBuf,
    window: String,
}
impl Typist {
    fn got(&self) -> String {
        String::from_utf8_lossy(&fs::read(&self.got).unwrap_or_default()).into()
    }
    /// Taps a key: the terminal must get exactly this, or nothing within three seconds.
    #[track_caller]
    fn types(&self, key: &str, want: &str) {
        let before = self.got();
        self.s.tap("", key);
        within(3.0, || self.got() != before);
        assert_eq!(self.got().strip_prefix(&before), Some(want), "after {key}");
    }
    fn chord(&self, key: &str) {
        self.s.key("", "Super_L", "down");
        self.s.tap("SUPER", key);
        self.s.key("", "Super_L", "up");
        pause(0.3);
    }
    fn searching(&self) -> bool {
        let layers = self.s.json("layers").to_string();
        layers.contains("\"mios-search\"")
    }
    /// Closes the search that a tap of Super opens, and goes back to the terminal.
    fn back(&self) {
        if self.searching() {
            self.s.tap("", "Escape");
            within(4.0, || !self.searching());
        }
        focus(&self.s, &self.window);
    }
    #[track_caller]
    fn focused(&self) {
        assert_eq!(self.s.json("activewindow")["address"], self.window);
    }
    /// Switches the room at once, whatever still goes on in it.
    fn toggle(&self) {
        let toggle = self.s.run(&self.s.host.launcher);
        toggle.args(["hyprland-3d-toggle"]).ok().unwrap();
    }
    #[track_caller]
    fn switch(&self, open: bool, seconds: f64) {
        self.toggle();
        let done = within(seconds, || in_room(&self.s) == open);
        assert!(done, "the room does not switch, open: {open}");
    }
    #[track_caller]
    fn enters(&self, stay: f64) {
        self.switch(true, 10.0);
        pause(stay);
    }
    /// Closes the room: the terminal must have the focus and the keys again.
    #[track_caller]
    fn leaves(&self) {
        self.switch(false, 15.0);
        pause(1.0);
        self.focused();
        self.types("k", "k");
        self.back();
    }
    /// Opens a second window, which must take the focus.
    #[track_caller]
    fn second(&mut self) -> String {
        let new = self.s.terminal("mios-input-second", "second", "sleep 300");
        let new = new.unwrap();
        let active = || self.s.json("activewindow")["address"] == new;
        assert!(within(5.0, active), "a new window does not take the focus");
        new
    }
    #[track_caller]
    fn end(&self, window: &str) {
        let pid = self.s.window(window).unwrap()["pid"].as_u64().unwrap();
        signal(pid as u32, "TERM");
        let gone = within(6.0, || self.s.window(window).is_none());
        assert!(gone, "the window stays open");
    }
}
fn inputd() -> Fallible<String> {
    let shipped = "/usr/libexec/mios/mios-inputd".to_string();
    let inputd = std::env::var("MIOS_INPUTD").unwrap_or(shipped);
    needs(&["alacritty", "pgrep"])?;
    needs_path(&inputd)?;
    Ok(inputd)
}
fn keyboard() -> Check {
    let (plan, plugin) = plan()?;
    let (inputd, before) = (inputd()?, outside());
    let mut s = plan.open()?;
    let got = s.out.join("keys.txt");
    let script = "stty -icanon -echo min 1; exec dd bs=1 status=none of=";
    let script = format!("{script}'{}'", got.display());
    let window = s.terminal("mios-input-rec", "keys", &script)?;
    assert!(focus(&s, &window) && within(10.0, || got.exists()));
    let mut t = Typist { s, got, window };
    t.types("k", "k");
    t.types("w", "w");
    t.chord("Alt_L");
    t.back();
    for round in 1..=3 {
        t.switch(true, 6.0);
        pause(1.2);
        t.focused();
        t.types("k", "k");
        t.types("w", "");
        let mut second = None;
        if round == 1 {
            let loaded = fs::read_to_string(format!("/proc/{}/maps", t.s.pid))?;
            has(&loaded, &[&plugin])?;
            // Super + left Alt gives the window every key, and takes them back.
            for want in ["w", ""] {
                t.chord("Alt_L");
                within(2.0, || t.searching());
                t.back();
                t.types("w", want);
            }
            for (state, owner, want) in [("on", t.window.as_str(), "w"), ("off", "0x0", "")] {
                let verb = format!("input:window {state}");
                t.s.run(&inputd).args(["dispatch", &verb]).ok()?;
                let owns = "string.format('0x%x', hl.plugin.hypr3d.input_owner())";
                let owns = t.s.ask(owns);
                assert!(owns.ends_with(owner), "{verb}: {owns}, not {owner}");
                t.types("w", want);
            }
            second = Some(t.second());
            pause(0.8);
            t.back();
            t.types("k", "k");
        }
        t.switch(false, 6.0);
        pause(1.0);
        t.focused();
        t.types("w", "w");
        // In the room the focus follows the crosshair, so the later rounds go without this window.
        if let Some(second) = second {
            t.end(&second);
            t.back();
        }
    }
    for (open, key) in [(true, "k"), (false, "w")] {
        t.chord("F12");
        let done = within(15.0, || in_room(&t.s) == open);
        assert!(done, "Super+F12 does nothing, open: {open}");
        assert!(!t.searching(), "Super+F12 opened the search too");
        pause(1.2);
        t.focused();
        t.types(key, key);
    }
    // Leaving with no window under the crosshair must still give the keyboard to a window.
    for dwell in [0.4, 0.15] {
        t.back();
        t.enters(dwell);
        t.leaves();
    }
    // Back into the room while it still closes.
    t.enters(1.0);
    t.toggle();
    t.enters(0.3);
    t.leaves();
    // Backed off every window.
    t.enters(1.5);
    t.s.hold("", "s", 2.5);
    pause(1.0);
    t.leaves();
    // The focused window closes in the room.
    let second = t.second();
    t.enters(1.0);
    t.end(&second);
    t.s.hold("", "s", 1.5);
    pause(1.0);
    t.leaves();
    finish(t.s, before)
}

/// A picture-in-picture window that the room manages.
struct Pip<'a> {
    s: &'a Session,
    id: String,
}
impl Pip<'_> {
    const TURNED: f64 = -0.7;
    fn of<'l>(&self, room: &'l Value) -> Option<&'l Value> {
        let id = |text: &str| u64::from_str_radix(text.trim_start_matches("0x"), 16).ok();
        let mut all = room["windows"].as_array()?.iter();
        all.find(|w| w["id"].as_str().and_then(id) == id(&self.id))
    }
    /// What the room says of the window, its degrees off the camera and its distance.
    #[track_caller]
    fn seen(&self) -> (Value, f64, f64) {
        let room = room(self.s, 2.0, |now| self.of(now).is_some());
        let window = self.of(&room).unwrap();
        let (off, far) = off_axis(window, &room["camera"]);
        (window.clone(), off, far)
    }
    fn walk(&self, key: &str, there: impl Fn(f64) -> bool) {
        for _ in 0..60 {
            if there(self.seen().2) {
                break;
            }
            self.s.hold("", key, 0.12);
        }
    }
    /// Opens the room with the camera three metres in front of the window, which is turned 40 degrees away.
    fn place(&self) -> Check {
        let (s, yaw) = (self.s, Self::TURNED);
        s.toggle_room()?;
        let now = room(s, 6.0, |now| settled(now) && self.of(now).is_some());
        assert!(now["room_input"].is_object(), "not the MiOS plugin: {now}");
        let window = self.of(&now).unwrap();
        let [x, y, z] = ["x", "y", "z"].map(|k| number(&now["camera"], k));
        let keep = ["scale", "left", "top", "width", "height"];
        let keep = keep.map(|k| format!("{k}={}", window[k])).join(",");
        let id = window["id"].as_str().unwrap();
        let place = format!("x={x},y={y},z={},yaw={yaw},pitch=0,roll=0", z - 3.0);
        let camera = format!("camera={{x={x},y={y},z={z},yaw=0,pitch=0,mode=0}}");
        let layout = format!("version=1,{camera},windows={{{{id='{id}',{place},{keep}}}}}");
        s.toggle_room()?;
        let lua = format!("hl.plugin.hypr3d.restore_layout({{{layout}}})");
        // The leaving room refuses this until it has closed.
        let told = || Some(s.ctl(&["eval", &lua])).filter(|t| !t.contains("close the room"));
        let told = wait(10.0, told).ok_or("the room never closed")?;
        assert!(!told.to_lowercase().contains("error"), "{told}");
        s.toggle_room()?;
        let turned = |w: &Value| (number(w, "yaw") - yaw).abs() < 0.02;
        let placed = |now: &Value| settled(now) && self.of(now).is_some_and(turned);
        room(s, 8.0, placed);
        let (window, off, far) = self.seen();
        assert!(far > 2.2 && off > 30.0, "{far} m, {off} degrees: {window}");
        Ok(())
    }
}
fn pip() -> Check {
    let (plan, _) = plan()?;
    let (inputd, before) = (inputd()?, outside());
    let mut session = plan.open()?;
    let id = session.terminal("mios-room-pip", "Picture-in-Picture", "sleep 900")?;
    let (s, window) = (&session, format!("window='address:{id}'"));
    s.dispatch(&format!("window.tag({{{window},tag='+mios-pip-managed'}})"))?;
    assert!(focus(s, &id));
    let pip = Pip { s, id: id.clone() };

    // Within 1 m the window stays as placed where within the shipped 2 m it turns.
    for near in [1.0, 2.0] {
        change(s, "face_distance", near)?;
        pip.place()?;
        let set = number(&room(s, 2.0, settled)["room_input"], "face_distance");
        assert!((set - near).abs() < 1e-3, "{set}, not {near}");
        pip.walk("w", |far| far < 1.6);
        s.hold("", "d", 0.25);
        let (start, mut series) = (Instant::now(), Vec::new());
        while start.elapsed().as_secs_f64() < 1.5 {
            series.push(pip.seen().1);
        }
        let (now, off, far) = pip.seen();
        println!("facing within {near} m: {far:.2} m away, {off:.1} degrees off");
        if near == 1.0 {
            assert!(off > 10.0 && far > 1.2 && now["facing"] != true, "{now}");
            leave(s)?;
        } else {
            assert!(off < 3.0 && far < 2.0 && now["facing"] == true, "{now}");
            assert!(eased(&series), "{series:.1?}");
        }
    }
    s.hold("", "a", 0.5);
    pause(1.2);
    let (_, off, far) = pip.seen();
    assert!(off < 3.0 && far < 2.1, "follows: {far} m, {off} degrees");
    pip.walk("s", |far| far > 2.5);
    pause(1.5);
    let (now, _, far) = pip.seen();
    let turned = (number(&now, "yaw") - Pip::TURNED).abs();
    let turned = turned.max(number(&now, "pitch").abs());
    assert!(turned < 0.02 && far > 2.1, "{far} m: {now}");

    let verb = |name: &str| {
        let verb = format!("hypr:hypr3d:{name}");
        s.run(&inputd).args(["dispatch", &verb]).ok()
    };
    let input = |key: &str| room(s, 2.0, |_| true)["room_input"][key].clone();
    let walking = input("sprint");
    for same in [false, true] {
        verb("sprint")?;
        assert!(within(2.0, || (input("sprint") == walking) == same));
    }

    focus(s, &id);
    for (turn, seconds) in [(0, 0.3), (900, 0.4), (0, 0.3)] {
        s.eval(&format!("hl.plugin.hypr3d.camera({turn}, 0)"))?;
        pause(seconds);
    }
    // The view may have come to rest on another window of the room, which then is the target.
    let nearest = || {
        let now = room(s, 2.0, |_| true);
        let all = now["windows"].as_array().unwrap().iter();
        all.map(|w| aim(&now["camera"], w)).fold(180.0, f64::min)
    };
    if nearest() < 10.0 {
        focus(s, &id);
    }
    let now = room(s, 2.0, settled);
    let away = aim(&now["camera"], pip.of(&now).unwrap());
    verb("recenter")?;
    let (start, mut path) = (Instant::now(), Vec::new());
    while start.elapsed().as_secs_f64() < 2.0 {
        path.push(nearest());
    }
    assert!(recentered(away, &path), "{away:.1}: {path:.1?}");

    let grabbing = || input("drag") == true || input("gesture") != 0;
    s.eval("hl.plugin.hypr3d.grab(\"on\")")?;
    assert!(within(2.0, grabbing), "nothing was grabbed");
    has(&s.ask("hl.plugin.hypr3d.cancel()"), &["grab"])?;
    assert!(within(2.0, || !grabbing()), "cancel keeps the grab");
    has(&s.ask("hl.plugin.hypr3d.cancel()"), &["none"])?;
    s.eval("hl.plugin.hypr3d.mode(\"cursor\")")?;
    verb("cancel")?;
    assert!(within(2.0, || input("cursor") == false));

    // Maximized, the window faces the camera from four metres.
    s.eval("hl.plugin.hypr3d.mode(\"camera\")")?;
    focus(s, &id);
    let maximize = |action: &str| {
        let how = format!("mode='maximized',action='{action}'");
        s.dispatch(&format!("window.fullscreen({{{window},{how}}})"))
    };
    maximize("set")?;
    let big = |now: &Value| now["pip_theatre"] != "0x0" && now["view_morph"] == 0;
    room(s, 6.0, big);
    pause(1.0);
    pip.walk("w", |far| far < 3.2);
    s.hold("", "d", 0.3);
    pause(1.5);
    let (now, off, far) = pip.seen();
    assert!(off < 3.0, "{off} degrees: {now}");
    assert!(far > 2.2 && far < 4.0, "{far} m: {now}");
    maximize("unset")?;
    finish(session, before)
}

/// Clones the source to `whole` and `without`; the second stops before the patch that needs room-input.
const APPLY: &str = r#"set -e
git() { command git -c safe.directory='*' "$@"; }
git clone -q "$1" "$2/whole"
git -C "$2/whole" checkout -q "$3"
cp -r "$2/whole" "$2/without"
repo=$4; to=$2; shift 4
for p; do git -C "$to/whole" apply "$repo/$p" || { echo "$p does not apply"; exit 1; }; done
for p; do case $p in
*-room-input.patch) ;;
*-input-transitions.patch) ! git -C "$to/without" apply "$repo/$p" || { echo "$p needs no base"; exit 1; }; exit 0 ;;
*) git -C "$to/without" apply "$repo/$p" ;;
esac; done
exit 1
"#;
fn patches() -> Check {
    let plugin = setting(&["desktop", "hyprland", "hypr3d"]);
    let shipped = plugin["source_repository"].as_str().unwrap().to_string();
    let mut source = needs_env("MIOS_H3D_UPSTREAM", "its source, or MIOS_TEST_ONLINE=1");
    if std::env::var("MIOS_TEST_ONLINE").is_ok_and(|v| v == "1") {
        source = source.or(Ok(shipped));
    }
    let source = source?;
    let tree = tempfile::tempdir()?;
    let revision = plugin["compatibility"]["revision"].as_str().unwrap();
    let patches = plugin["patches"].as_array().unwrap().iter();
    let mut apply = run("sh").limit(110).args(["-c", APPLY, "sh", &source]);
    apply = apply.args([tree.path()]).args([revision]).args([repo()]);
    for name in ["HTTPS_PROXY", "GIT_SSL_CAINFO"] {
        apply = apply.env(name, std::env::var(name).unwrap_or_default());
    }
    apply.args(patches.map(|p| p.as_str().unwrap())).ok()?;
    let source = fs::read_to_string(tree.path().join("whole/src/main.cpp"))?;
    let ordered = |function: &str, steps: &[&str]| {
        let start = source.find(&format!("\nstatic void {function}() {{\n"));
        let body = source[start.unwrap()..].split("\n}\n").next().unwrap();
        let places: Option<Vec<_>> = steps.iter().map(|s| body.find(s)).collect();
        places.is_some_and(|p| p.is_sorted())
    };
    // The room's focus is read before it is dropped, and given back once the window is in its place.
    let read = "exitFocus = Compat::focusedWindow()";
    let give = "restoreFocusAfterRoom(exitFocus)";
    let save = "g_preRoomFocus = Compat::focusedWindow()";
    let (leave, drop) = ("deactivate3D", "clearAimFocus();");
    assert!(ordered(leave, &[read, drop]));
    assert!(ordered(leave, &["unghostWindows();", give]));
    assert!(ordered(leave, &[give, "fireOnState(false)"]));
    assert!(ordered("enter3D", &[save, "g_active = true;"]));
    assert!(ordered("enter3D", &[save, drop]) && !ordered("enter3D", &[drop, save]));
    Ok(())
}

fn paint(colour: impl Fn(f64, f64) -> f64) -> Picture {
    let light = |(x, y)| (colour(f64::from(x) + 0.5, f64::from(y) + 0.5) * 255.0).round() as u8;
    let rgb = grid(0..1920, 0..1080).flat_map(|p| [light(p); 3]).collect();
    let (width, height) = (1920, 1080);
    Picture { width, height, rgb }
}
/// The page in made-up light: a wedge past its round corners, rings round its white marks, its own light.
fn page(wedge: f64, ring: f64, pane: f64) -> Picture {
    paint(|x, y| {
        let (dx, dy) = ((x - 960.0).abs() - 672.0, (y - 540.0).abs() - 422.0);
        let mark = [(x - 260.0) % 16.0 - 8.0, (y - 710.0).rem_euclid(16.0)];
        let marked = |reach: f64| mark.iter().all(|d| *d > -reach && *d < 3.0 + reach);
        match (710.0..790.0).contains(&y) {
            _ if dx > 28.0 || dy > 28.0 => 0.5,
            _ if dx > 0.0 && dy > 0.0 && dx.hypot(dy) > 28.0 => wedge,
            true if marked(0.0) => 1.0,
            true if marked(2.0) => pane - ring,
            _ => pane,
        }
    })
}
fn judges_windows() -> Check {
    let (good, ringed) = (page(0.5, 0.0, 0.25), page(0.5, 0.08, 0.25));
    let gray = Gray::of(&good);
    clean_corners(&gray, 28.0)?;
    assert!(clean_corners(&Gray::of(&page(0.48, 0.0, 0.25)), 28.0).is_err());
    // A halo past the outline, faint rings, and a dark spot at every mark.
    let changed = |spots: Vec<(i32, i32)>, by: f64| {
        let mut g = Gray(gray.0.clone());
        let at = spots.into_iter().map(|(x, y)| (y * 1920 + x) as usize);
        at.for_each(|i| g.0[i] -= by);
        g
    };
    let halo = changed(grid(240..258, 70..1010).collect(), 0.05);
    assert!(clean_corners(&halo, 28.0).is_err());
    no_halos(&gray, &gray)?;
    assert!(no_halos(&Gray::of(&ringed), &gray).is_err());
    assert!(no_halos(&Gray::of(&page(0.5, 0.012, 0.25)), &gray).is_err());
    let spots = grid(0..100, 0..5).map(|(x, y)| (266 + 16 * x, 711 + 16 * y));
    let spots = spots.filter(|(x, _)| *x < 1650).collect();
    assert!(no_halos(&changed(spots, 0.1), &gray).is_err());
    same_glass(&good, &good)?;
    let mut tinted = good.clone();
    let blue = tinted.rgb.iter_mut().skip(2).step_by(3);
    blue.for_each(|b| *b = b.saturating_add(20));
    assert!(same_glass(&tinted, &good).is_err());
    assert!(same_glass(&page(0.5, 0.0, 0.12), &good).is_err());
    // Sloping rules one pixel high, whole or dashed.
    let ruled = |dash: f64| {
        Gray::of(&paint(|x, y| {
            let off = (y - 640.0 - x * 0.05).rem_euclid(60.0);
            let on = (1.0 - off.min(60.0 - off)).max(0.0);
            0.25 + 0.5 * on * (1.0 - dash * (0.5 + 0.5 * (x * 0.7).sin()))
        }))
    };
    let whole = ruled(0.0);
    unbroken_rules(&whole, &whole, 700..1150)?;
    for dash in [0.3, 0.8] {
        assert!(unbroken_rules(&ruled(dash), &whole, 700..1150).is_err());
    }
    // Text behind a pane, blurred more or less.
    let stack = |sharp: f64, direct: f64| {
        let depth = |x: f64| if x > 510.0 { sharp } else { direct };
        let text = |x: f64, y: f64| (x * 2.0).sin() * (y * 2.0).sin();
        Gray::of(&paint(|x, y| 0.5 + depth(x) * text(x, y)))
    };
    let flat = stack(0.1, 0.4);
    same_frost(&stack(0.11, 0.4), &flat)?;
    for (sharp, direct) in [(0.3, 0.4), (0.02, 0.4), (0.11, 0.2)] {
        assert!(same_frost(&stack(sharp, direct), &flat).is_err());
    }
    Ok(())
}
fn judges_drawing() -> Check {
    let over = |x: f64, y: f64| y - 320.0 - 0.17 * x;
    let stepped = Gray::of(&paint(|x, y| over(x, y).signum().max(0.0)));
    let smooth = Gray::of(&paint(|x, y| (over(x, y) + 0.5).clamp(0.0, 1.0)));
    smoother(&stepped, &smooth, &smooth)?;
    assert!(smoother(&stepped, &stepped, &smooth).is_err());
    assert!(smoother(&smooth, &smooth, &smooth).is_err());
    // A single size with hardly a wrong pixel proves nothing.
    let mut few = Gray(smooth.0.clone());
    (400..440).for_each(|x| few.0[(x * 17 / 100 + 320) * 1920 + x] = 0.0);
    assert!(smoother(&few, &smooth, &smooth).is_err());

    let round = |place: &dyn Fn(usize) -> f64| -> [Vec<f64>; 2] {
        [15, 1].map(|step| (0..360).step_by(step).map(place).collect())
    };
    assert_eq!([0, 90, 180, 270].map(mirrored), [0.5, 1.0, 0.5, 0.0]);
    let [ahead, strip] = round(&mirrored);
    wraps_once(&ahead, &strip)?;
    // One wallpaper on each of four walls, and one with a seam behind.
    let [ahead, strip] = round(&|yaw| mirrored(yaw * 4 % 360));
    assert!(wraps_once(&ahead, &strip).is_err());
    assert!(quarter(&strip) > 0.6);
    let [ahead, strip] = round(&|yaw| ((yaw + 180) % 360) as f64 / 360.0);
    assert!(wraps_once(&ahead, &strip).is_err());
    Ok(())
}
fn judges_turns() -> Check {
    let at = |x: f64, z: f64, yaw: f64| json!({"x": x, "y": 1.6, "z": z, "yaw": yaw, "pitch": 0});
    let same = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a}, not {b}");
    let (right, camera) = (std::f64::consts::FRAC_PI_2, at(0.0, 0.0, 0.0));
    for (window, off, past) in [
        (at(0.0, -3.0, 0.0), 0.0, 0.0),
        (at(0.0, -3.0, -0.7), 0.7f64.to_degrees(), 0.0),
        (at(-3.0, 0.0, right), 0.0, 90.0),
    ] {
        same(off_axis(&window, &camera).0, off);
        same(off_axis(&window, &camera).1, 3.0);
        same(aim(&camera, &window), past);
    }
    same(aim(&at(0.0, 0.0, right), &at(3.0, 0.0, 0.0)), 0.0);
    assert!(eased(&[9.0, 7.0, 5.0, 3.0, 1.5, 0.4]));
    for snapped in [&[9.0, 0.1, 0.1, 0.1], &[0.1; 4], &[3.0, 2.0, 1.5, 1.2]] {
        assert!(!eased(snapped), "{snapped:?}");
    }
    assert!(recentered(60.0, &[50.0, 20.0, 1.0]));
    assert!(!recentered(60.0, &[0.5]) && !recentered(60.0, &[50.0, 30.0]));
    assert!(!recentered(10.0, &[5.0, 1.0]) && !recentered(60.0, &[]));
    Ok(())
}

pub const CASES: &[Case] = &[
    ("live room: keyboard and focus", keyboard),
    ("live room: a PiP faces the viewer, room verbs", pip),
    ("live room: windows as on the desktop", windows),
    ("live room: edges, wallpaper and cost", drawing),
    ("room patches on their upstream source", patches),
    ("room windows are judged right", judges_windows),
    ("room edges and wallpaper are judged right", judges_drawing),
    ("room angles and turns are judged right", judges_turns),
];
