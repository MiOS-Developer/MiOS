// AI-hint: Live tests of picture-in-picture windows in a private session: adoption, packing, size magnets, stay-on-top, fullscreen, the 3D room and the app drawer.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tools/native/mios-pip-gravity/src/main.rs, usr/share/mios/mios.toml, usr/share/doc/mios/desktop-pip.md
//! `MIOS_PIP_GRAVITY` names another build of the daemon, `MIOS_HYPR3D_SO` another 3D room plugin.
use super::*;
use std::collections::BTreeMap;

type Place = [f64; 4];
/// Where each window is, by address.
type Slots = BTreeMap<String, Place>;

const TITLE: &str = "Picture-in-Picture";
const SLEEP: &str = "exec sleep 900";
/// Enough PiPs to squeeze both rails below their natural size, so a freed slot would let the others grow.
const SQUEEZE: usize = 10;

// Keys of [desktop.pip_gravity]. Each turns one behaviour off, so that its check is seen to fail.
const FEW_RULES: &str = r#"match = [
    {title='^Picture-in-Picture$'},
    {class='^discord$', initial_title='^Discord Popout$'},
    {class='^chromium-browser$', sibling_class='^spotify$'}]"#;
const NO_MAGNETS: &str = "min_width_px=0\nsize_snap_px=0\nresize_snap_proximity_px=0";
const NOT_ABOVE: &str = "keep_above=false";
const PANE_IS_A_BAR: &str = "hud_max_height_frac=1.0\nhud_settle_ms=0";

/// `each!(seen; "what" => holds, ..)` names the first thing that does not hold, with what was seen.
macro_rules! each {
    ($seen:expr; $($what:literal => $holds:expr),+) => {
        match [$(($what, $holds)),+].iter().find(|one| !one.1) {
            Some((what, _)) => Err(format!("not so: {what}\n{:?}", $seen).into()),
            None => Check::Ok(()),
        }
    };
}
fn overlap(a: Place, b: Place) -> bool {
    let along = |i: usize| a[i] < b[i] + b[i + 2] - 1.0 && b[i] < a[i] + a[i + 2] - 1.0;
    along(0) && along(1)
}
/// Whether a place is in the area across (0) or down (1).
fn within(p: &Place, area: Place, i: usize) -> bool {
    p[i] >= area[i] - 1.0 && p[i] + p[i + 2] <= area[i] + area[i + 2] + 1.0
}
/// PiPs side by side on the flank rails, in the work area and off the bars.
fn packed(pips: &[Place], area: Place, bars: &[Place], margin: f64) -> Check {
    let apart = |(i, a): (usize, &Place)| pips[..i].iter().all(|b| !overlap(*a, *b));
    let inside = |p: &Place| within(p, area, 0) && within(p, area, 1);
    let railed = |p: &Place| {
        let right = area[0] + area[2] - margin;
        (p[0] - area[0] - margin).abs() <= 1.0 || (p[0] + p[2] - right).abs() <= 1.0
    };
    let clear = |p: &Place| bars.iter().all(|bar| !overlap(*p, *bar));
    each!((pips, area, bars);
        "no PiP covers another" => pips.iter().enumerate().all(apart),
        "every PiP is in the work area" => pips.iter().all(inside),
        "every PiP is clear of the bars" => pips.iter().all(clear),
        "every PiP is on a flank rail" => pips.iter().all(railed)
    )
}
fn colour([r, g, b]: [u8; 3]) -> &'static str {
    match (r > 150, b > 150, r < 110, g < 110, b < 110) {
        (true, _, _, true, true) => "red",
        (_, true, true, true, _) => "blue",
        _ => "other",
    }
}
/// The windows, except `skip`, that were ever anywhere else, or gone.
fn moved(samples: &[Slots], from: &Slots, skip: &str) -> Vec<String> {
    let still = |name: &String| samples.iter().all(|s| s.get(name) == from.get(name));
    let names = from.keys().filter(|name| *name != skip && !still(name));
    names.cloned().collect()
}
/// Where a PiP came to rest: at launch, then resized to tiny, near its launch width, the largest,
/// near the largest and near the smallest size.
type Sizes = [Place; 6];
fn magnets(all: &Sizes, area: Place, margin: f64, smallest: f64) -> Check {
    let near = |a: f64, b: f64, by: f64| (a - b).abs() <= by;
    let [launch, tiny, near_launch, top, near_top, near_smallest] = all;
    let fits = |i: usize| top[i] <= area[i] - 2.0 * margin + 1.0;
    // The daemon's own settle threshold is 3 on the free axis.
    let at_top = near(near_top[2], top[2], 3.0) && near(near_top[3], top[3], 1.0);
    each!((all, area);
        "near its launch width it takes that width" => near(near_launch[2], launch[2], 1.0),
        "the largest size is inside the work area" => fits(2) && fits(3),
        "a size below the smallest springs back" => near(tiny[2], smallest, 1.0),
        "near the largest size it takes that size" => at_top,
        "near the smallest size it takes that size" => near(near_smallest[2], smallest, 1.0)
    )
}
fn tags(window: &Value) -> Vec<&str> {
    let tags = window["tags"].as_array().into_iter().flatten();
    tags.filter_map(Value::as_str).collect()
}
fn managed(window: &Value) -> bool {
    let on = |tag: &&str| tag.trim_end_matches('*') == "mios-pip-managed";
    tags(window).iter().any(on)
}
fn adopted(window: &Value) -> bool {
    managed(window) && window["pinned"] == true && window["floating"] == true
}
fn no_dissolve(window: &Value) -> bool {
    let off = |tag: &&str| tag.starts_with("shader_open:") && tag.contains("none-open");
    tags(window).iter().any(off)
}
/// Every size the daemon took for the person's own; the room's flights are not.
fn resizes(log: &str) -> Vec<&str> {
    log.lines().filter(|l| l.contains("natural size")).collect()
}

/// The settings with these keys of [desktop.pip_gravity] changed.
fn changed(settings: &str, changes: &str) -> Fallible<String> {
    let mut all: toml::Table = settings.parse()?;
    let table = all["desktop"]["pip_gravity"].as_table_mut().unwrap();
    for (key, value) in changes.parse::<toml::Table>()? {
        let old = table.insert(key.clone(), value);
        old.ok_or(format!("[desktop.pip_gravity] has no {key}"))?;
    }
    Ok(all.to_string())
}
/// A desktop that never counts as a phone: there every new window is tiled, whatever its rules say.
fn desktop() -> Plan {
    Plan::default().set("desktop.mobile", "enabled", "false")
}
fn room_plugin() -> PathBuf {
    let shipped = setting(&["desktop", "hyprland", "hypr3d", "path"]).as_str();
    std::env::var_os("MIOS_HYPR3D_SO").map_or(shipped.unwrap().into(), PathBuf::from)
}
/// The same with a 3D room that is cheap to draw and leaves windows at their size.
fn room_desktop() -> Plan {
    let room = "desktop.hyprland.hypr3d";
    let quality = format!("{room}.config.render");
    let mut plan = desktop()
        .set(room, "path", &format!("{:?}", room_plugin()))
        .set(&format!("{room}.spawn"), "enabled", "false")
        .set(&format!("{room}.config.world"), "grid", "false");
    let cheap = "scale=1.0 msaa=0 sharpen=0.0 texture_supersample=false anisotropy=1";
    for (key, value) in cheap.split(' ').filter_map(|one| one.split_once('=')) {
        plan = plan.set(&quality, key, value);
    }
    plan
}
fn daemon() -> PathBuf {
    let built = PathBuf::from(std::env::var_os("MIOS_NATIVE_BIN_DIR").unwrap_or_default());
    let built = Some(built.join("mios-pip-gravity")).filter(|path| path.is_file());
    let built = built.unwrap_or_else(|| "/usr/libexec/mios/mios-pip-gravity".into());
    std::env::var_os("MIOS_PIP_GRAVITY").map_or(built, PathBuf::from)
}

/// The desktop's own portal mounts; another row's session may have one meanwhile.
fn portals() -> usize {
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let own = |l: &&str| l.contains("fuse.portal") && !l.contains("/mios-nested-desktop-");
    mounts.lines().filter(own).count()
}
/// Runs the case in a session with its dock up. The desktop around it may resize the session's
/// window: places measured then mean nothing, so the case starts over.
fn on(plan: fn() -> Plan, programs: &[&str], case: fn(&mut Session) -> Check) -> Check {
    Host::here()?;
    needs(&["alacritty"])?;
    needs(programs)?;
    needs_path(daemon())?;
    let mounts = portals();
    for _ in 0..4 {
        let mut session = plan().open()?;
        let dock = || layers(&session, &["mios-dock"]).pop();
        wait(20.0, dock).ok_or("the session's dock never showed")?;
        pause(2.0); // the shell takes its place
        let output = |s: &Session| format!("{} {:.0?}", s.monitor()["name"], s.size());
        let before = output(&session);
        let done = case(&mut session);
        let alive = session.alive();
        let same = !alive || output(&session) == before;
        if same {
            done?;
        }
        let runtime = session.runtime.clone();
        session.close()?;
        each!(runtime;
            "the session lived to the end" => alive,
            "the session's runtime folder is gone" => !runtime.exists(),
            "the portal mounts are as before" => portals() == mounts
        )?;
        if same {
            return Ok(());
        }
    }
    Err("the desktop around it kept resizing the session's window".into())
}
/// Starts the daemon with these changes to the session's settings.
fn gravity(session: &mut Session, name: &str, changes: &str) -> Fallible<u32> {
    let shipped = fs::read_to_string(session.out.join("mios.toml"))?;
    let settings = session.out.join(format!("{name}.toml"));
    write(&settings, &changed(&shipped, changes)?);
    let mut command = session.command(daemon());
    command
        .env("MIOS_VENDOR_TOML", settings)
        .env("MIOS_PIP_GRAVITY_TRACE", "1");
    let pid = session.start(name, &mut command)?;
    pause(0.5);
    Ok(pid)
}
/// A terminal that stands in for another program's window, in one colour if asked.
fn stand_in_for(
    session: &mut Session,
    (class, title): (&str, &str),
    script: &str,
    colour: Option<&str>,
) -> Fallible<String> {
    let look = format!("look-{class}-{}.toml", session.windows().len());
    let look = session.out.join(look);
    let paint = |c| format!("[colors.primary]\nbackground = \"#{c}\"\nforeground = \"#{c}\"\n");
    // With --title the window could not change its title later.
    let renames = script.contains("]2;");
    let text = format!("[window]\nopacity = 1.0\ndecorations = \"None\"\ndynamic_title = {renames}\ntitle = \"{title}\"\n");
    write(&look, &(text + &colour.map(paint).unwrap_or_default()));
    let mut command = session.command("alacritty");
    command.arg("--config-file").arg(look);
    command.args(["--class", class, "-e", "sh", "-c", script]);
    let address = session.opened(class, &mut command)?;
    if colour.is_some() {
        act(session, &address, "tag", "tag='+hyprglass_disabled'")?;
    }
    Ok(address)
}
fn window(session: &mut Session, class: &str, title: &str) -> Fallible<String> {
    stand_in_for(session, (class, title), SLEEP, None)
}
fn act(session: &Session, address: &str, call: &str, with: &str) -> Fallible<String> {
    let window = format!("window='address:{address}'");
    session.dispatch(&format!("window.{call}({{{window},{with}}})"))
}
fn screen(session: &Session, address: &str, mode: &str, action: &str) -> Fallible<String> {
    let with = format!("mode='{mode}',action='{action}'");
    act(session, address, "fullscreen", &with)
}
/// Does "move" to this place or "resize" to this size.
fn put(session: &Session, address: &str, how: &str, to: [f64; 2]) -> Fallible<String> {
    let exact = if how == "resize" { ",exact=true" } else { "" };
    let with = format!("x={},y={}{exact}", to[0] as i64, to[1] as i64);
    act(session, address, how, &with)
}
/// Closes every window but the session's own terminal.
fn clear(session: &Session) -> Check {
    let other = |w: &Value| w["class"] != "mios-nested-terminal";
    let left = || session.windows().into_iter().filter(other);
    for window in left() {
        // One program may own two of them.
        act(session, window["address"].as_str().unwrap(), "close", "").ok();
    }
    let gone = wait(10.0, || left().next().is_none().then_some(()));
    Ok(gone.ok_or("a stand-in window stays open")?)
}
fn layers(session: &Session, names: &[&str]) -> Vec<Place> {
    let all = session.json("layers");
    let outputs = all.as_object().into_iter().flat_map(|all| all.values());
    let levels = outputs.filter_map(|one| one["levels"].as_object());
    let layers = levels.flat_map(|l| l.values()).filter_map(Value::as_array);
    let named = |l: &&Value| names.contains(&l["namespace"].as_str().unwrap_or_default());
    let place = |l: &Value| ["x", "y", "w", "h"].map(|key| l[key].as_f64().unwrap());
    layers.flatten().filter(named).map(place).collect()
}
fn work_area(session: &Session) -> Place {
    let (one, (width, height)) = (session.monitor(), session.size());
    let [left, top, right, bottom] = [0, 1, 2, 3].map(|i| one["reserved"][i].as_f64().unwrap());
    let [x, y] = [("x", left), ("y", top)].map(|(key, bar)| one[key].as_f64().unwrap() + bar);
    [x, y, width - left - right, height - top - bottom]
}
/// A length of [desktop.pip_gravity], or of the setting it names.
fn metric(key: &str) -> f64 {
    let value = setting(&["desktop", "pip_gravity", key]);
    let named = |path: &str| setting(&path.split('.').collect::<Vec<_>>());
    let value = value.as_str().map_or(value, named);
    value.as_integer().unwrap() as f64
}
fn slots(session: &Session, pips: &[String]) -> Slots {
    let keys = [("at", 0), ("at", 1), ("size", 0), ("size", 1)];
    let mut found = Slots::new();
    for window in session.windows() {
        let address = window["address"].as_str().unwrap_or_default().to_string();
        if pips.contains(&address) {
            let place = keys.map(|(key, i)| window[key][i].as_f64().unwrap());
            found.insert(address, place);
        }
    }
    found
}
/// The windows' places once they were still for 2 seconds; the last ones seen if they never are.
fn rest(session: &Session, pips: &[String]) -> Slots {
    let mut last = (slots(session, pips), Instant::now());
    wait(20.0, || {
        let now = slots(session, pips);
        if now != last.0 {
            last = (now, Instant::now());
        }
        (last.1.elapsed().as_secs_f64() >= 2.0).then_some(())
    });
    last.0
}
fn sample(session: &Session, pips: &[String], seconds: f64) -> Vec<Slots> {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    let mut seen = Vec::new();
    while Instant::now() < end {
        seen.push(slots(session, pips));
        pause(0.05);
    }
    seen
}
/// This many red PiPs, and where they came to rest.
fn crowd(session: &mut Session, count: usize) -> Fallible<(Vec<String>, Slots)> {
    let mut pips = Vec::new();
    for i in 0..count {
        let who = (&*format!("pipt-m{i}"), TITLE);
        pips.push(stand_in_for(session, who, SLEEP, Some("ff0000"))?);
    }
    let slots = rest(session, &pips);
    each!(&slots; "every PiP is there" => slots.len() == count)?;
    Ok((pips, slots))
}
fn smallest(slots: &Slots) -> String {
    let by = |a: &&String, b: &&String| slots[*a][2].total_cmp(&slots[*b][2]);
    slots.keys().min_by(by).unwrap().clone()
}
/// The colour seen this far down and right of the middle of a place.
fn seen_at(session: &Session, name: &str, at: Place, off: f64) -> Fallible<&'static str> {
    let picture = session.picture(name)?;
    let scale = picture.width as f64 / session.size().0;
    let [x, y] = [0, 1].map(|i| ((at[i] + at[i + 2] / 2.0 + off) * scale) as usize);
    Ok(colour(picture.at(x, y)))
}
/// Opens the programs that have PiP windows, and others that look like them. Exactly `wanted` must
/// become PiPs; gives their addresses.
fn adoption(session: &mut Session, wanted: &str) -> Fallible<Vec<String>> {
    let track = "Any track \u{2022} Any artist";
    let mini = format!("alacritty msg create-window --class chromium-browser --title '{track}' -e sleep 900; {SLEEP}");
    let renamed = "sleep 1.5; printf '\\033]2;Voice Connected\\007'; exec sleep 900";
    let mut all = BTreeMap::new();
    for (name, class, title, script) in [
        ("discord popout", "discord", "Discord Popout", renamed),
        ("discord", "discord", "Friends - Discord", SLEEP),
        ("vesktop popout", "vesktop", "Discord Popout", SLEEP),
        ("spotify", "spotify", "Spotify Premium", &mini),
        ("chromium", "chromium-browser", track, SLEEP),
        ("chromium pip", "chromium", "Picture in picture", SLEEP),
        ("firefox pip", "firefox", TITLE, SLEEP),
    ] {
        let address = stand_in_for(session, (class, title), script, None)?;
        if name == "spotify" {
            // Its mini-player is a second window of the same program.
            let owner = session.window(&address).ok_or("spotify closed")?["pid"].clone();
            let second = |w: &Value| w["class"] == "chromium-browser" && w["pid"] == owner;
            let second = wait(5.0, || session.windows().into_iter().find(second));
            let second = second.ok_or("the Spotify stand-in opened no mini-player")?;
            let address = second["address"].as_str().unwrap();
            all.insert(address.to_string(), "spotify mini-player");
        }
        all.insert(address, name);
    }
    let named = |name: &str| {
        let address = all.iter().find(|(_, n)| **n == name).unwrap().0;
        session.window(address).ok_or(format!("{name} closed"))
    };
    let other = named("chromium")?;
    let plain = no_dissolve(&named("chromium pip")?) && no_dissolve(&named("discord popout")?);
    each!(&other;
        "PiPs and popouts open without the dissolve effect" => plain,
        "an ordinary window keeps it" => !no_dissolve(&other),
        "an ordinary window is not pinned" => other["pinned"] == false
    )?;
    let (mut got, end) = (BTreeMap::new(), Instant::now() + Duration::from_secs(4));
    while Instant::now() < end {
        for window in session.windows() {
            let address = window["address"].as_str().unwrap_or_default();
            if let Some(name) = all.get(address).filter(|_| adopted(&window)) {
                got.insert(*name, address.to_string());
            }
        }
        pause(0.02);
    }
    let names = got.keys().copied().collect::<Vec<_>>().join(", ");
    if names != wanted {
        return Err(format!("became PiPs: {names}; not: {wanted}").into());
    }
    let popout = named("discord popout")?;
    each!(&popout;
        "the popout has its new title" => popout["title"] == "Voice Connected",
        "the popout is still a PiP" => managed(&popout)
    )?;
    Ok(got.into_values().collect())
}
fn sizes(session: &mut Session, name: &str, changes: &str) -> Fallible<(Sizes, Place)> {
    let pid = gravity(session, name, changes)?;
    let pip = [window(session, "pipt-size", TITLE)?];
    let at_rest = || rest(session, &pip).remove(&pip[0]).ok_or("the PiP closed");
    let launch = at_rest()?;
    let to = |width: f64| -> Fallible<Place> {
        let high = width * launch[3] / launch[2];
        put(session, &pip[0], "resize", [width, high])?;
        pause(0.2);
        Ok(at_rest()?)
    };
    let area = work_area(session);
    let (tiny, near_launch) = (to(60.0)?, to(launch[2] + 14.0)?);
    let top = to(area[2] - 4.0)?;
    let (near_top, near_smallest) = (to(top[2] - 15.0)?, to(175.0)?);
    session.stop(pid);
    clear(session)?;
    let all = [launch, tiny, near_launch, top, near_top, near_smallest];
    Ok((all, area))
}
/// Takes a PiP's pin away under a window that covers it: whether it is pinned, and what is seen.
fn unpinned(session: &Session, pip: &str, cover: &str, at: Place) -> Fallible<(bool, String)> {
    put(session, cover, "move", [at[0] + 10.0, at[1] + 10.0])?;
    put(session, cover, "resize", [at[2], at[3]])?;
    act(session, cover, "alter_zorder", "mode='top'")?;
    act(session, pip, "pin", "action='disable'")?;
    pause(1.5);
    let pinned = session.window(pip).ok_or("the PiP closed")?["pinned"] == true;
    Ok((pinned, seen_at(session, "unpinned", at, 20.0)?.into()))
}
/// Restores a maximized or fullscreen PiP: the others never moved and everything is as before.
fn restore(session: &Session, one: &str, mode: &str, seen: &[Slots], before: &Slots) -> Check {
    screen(session, one, mode, "unset")?;
    let pips: Vec<String> = before.keys().cloned().collect();
    let (others, after) = (moved(seen, before, one), rest(session, &pips));
    let back = session.window(one).ok_or("the PiP closed")?;
    each!((mode, &others, before, &after);
        "the neighbours keep their slots" => others.is_empty(),
        "every PiP is back where it was" => after == *before,
        "the PiP is pinned again" => back["pinned"] == true
    )
}
/// Opens or leaves the 3D room, and lets the flight end.
fn room(session: &Session, flight: f64) -> Check {
    session.toggle_room()?;
    pause(flight);
    Ok(())
}
/// Opens or closes the app drawer, which is the dock grown to a pane.
fn drawer(session: &Session, open: bool) -> Check {
    let tall = |dock: &Place| dock[3] > 300.0;
    let pane = || layers(session, &["mios-dock"]).iter().any(tall);
    if pane() != open {
        let shell = setting(&["desktop", "nested", "shell_entry"]).as_str();
        let ipc = session.run("quickshell").args(["ipc", "--path"]);
        let call = [shell.unwrap(), "--any-display", "call", "drawer", "toggle"];
        ipc.args(call).ok()?;
        let changed = wait(5.0, || (pane() == open).then_some(()));
        changed.ok_or(format!("the drawer's open state never became {open}"))?;
    }
    Ok(())
}
/// Opens the drawer over a PiP and closes it: where the PiP was before, meanwhile and after.
fn under_drawer(session: &Session, pip: &[String]) -> Fallible<(Slots, Vec<Slots>, Slots)> {
    let before = rest(session, pip);
    drawer(session, true)?;
    let samples = sample(session, pip, 4.0);
    let panes = layers(session, &["mios-dock"]);
    let below = panes.iter().any(|pane| overlap(before[&pip[0]], *pane));
    each!((&before, panes); "the drawer opens over the PiP" => below)?;
    drawer(session, false)?;
    pause(2.0);
    Ok((before, samples, slots(session, pip)))
}

pub const CASES: &[Case] = &[
    ("the judgements on PiP windows tell good from bad", || {
        let area = [0.0, 40.0, 1280.0, 700.0];
        let bars = [[400.0, 730.0, 480.0, 50.0]];
        let at = |x, y| [x, y, 200.0, 120.0];
        let good = [at(8.0, 48.0), at(8.0, 176.0), at(1072.0, 48.0)];
        packed(&good, area, &bars, 8.0)?;
        for (place, why) in [
            (at(8.0, 160.0), "covers another"),
            (at(8.0, 700.0), "in the work area"),
            ([8.0, 600.0, 500.0, 139.0], "clear of the bars"),
            (at(20.0, 176.0), "flank rail"),
        ] {
            let told = packed(&[good[0], place], area, &bars, 8.0).unwrap_err();
            has(&told.to_string(), &[why])?;
        }
        assert_eq!([[255, 0, 0], [0, 0, 255]].map(colour), ["red", "blue"]);
        assert_eq!([[160, 120, 90], [200; 3], [0; 3]].map(colour), ["other"; 3]);
        let at = |a, b| Slots::from([("a".to_string(), a), ("b".to_string(), b)]);
        let (still, grown) = (at(good[0], good[1]), at(good[0], good[2]));
        let mut gone = still.clone();
        gone.remove("b");
        assert!(moved(&[still.clone(), still.clone()], &still, "").is_empty());
        assert_eq!(moved(&[still.clone(), grown.clone()], &still, ""), ["b"]);
        assert_eq!(moved(&[gone], &still, ""), ["b"]);
        assert!(moved(&[grown], &still, "b").is_empty());
        let all = |widths: [f64; 6]| widths.map(|width| [8.0, 48.0, width, width / 2.0]);
        let fine = [300.0, 160.0, 301.0, 1264.0, 1262.0, 161.0];
        magnets(&all(fine), area, 8.0, 160.0)?;
        for (at, width, why) in [
            (1, 60.0, "springs back"),
            (2, 314.0, "launch width"),
            (3, 1276.0, "inside the work area"),
            (4, 1249.0, "near the largest"),
            (5, 175.0, "near the smallest"),
        ] {
            let mut broken = fine;
            broken[at] = width;
            let told = magnets(&all(broken), area, 8.0, 160.0).unwrap_err();
            has(&told.to_string(), &[why])?;
        }
        let window = |tag: &str| json!({"tags": ["x", tag]});
        assert!(managed(&window("mios-pip-managed*")) && !managed(&window("mios-pip-managed-not")));
        assert!(no_dissolve(&window("shader_open:/r/x-none-open.glsl")));
        assert!(!no_dissolve(&window("shader_open_default:/none-open")));
        assert!(!no_dissolve(&json!({})));
        let log = "room released, natural (1, 2)\nnatural size (1, 2) -> (3, 4)";
        assert_eq!(resizes(log), ["natural size (1, 2) -> (3, 4)"]);
        Ok(())
    }),
    ("the PiP cases' own settings are accepted", || {
        let settings: toml::Table = room_desktop().settings.parse()?;
        let desktop = &settings["desktop"];
        let room = &desktop["hyprland"]["hypr3d"];
        let off = [&desktop["mobile"], &room["spawn"]].map(|table| table["enabled"].as_bool());
        assert_eq!(off, [Some(false); 2]);
        assert_eq!(room["path"].as_str(), room_plugin().to_str());
        assert_eq!(room["config"]["render"]["msaa"].as_integer(), Some(0));
        assert!(metric("rail_margin") > 0.0);
        for changes in ["", FEW_RULES, NO_MAGNETS, NOT_ABOVE, PANE_IS_A_BAR] {
            let dir = tempfile::tempdir()?;
            let file = dir.path().join("mios.toml");
            write(&file, &changed(text("usr/share/mios/mios.toml"), changes)?);
            let check = native("mios-pip-gravity").args(["check"]);
            let told = check.env("MIOS_VENDOR_TOML", &file).ok()?;
            has(&told, &["ok enabled=true rails L=true R=true matchers=3"])?;
        }
        assert!(changed("[desktop.pip_gravity]\n", NOT_ABOVE).is_err());
        Ok(())
    }),
    ("every program's PiPs are adopted and packed", || {
        on(desktop, &[], |session| {
            // The window rules alone, before any daemon runs.
            for (class, title, floats) in [
                ("chromium", "Picture in picture", true),
                ("firefox", TITLE, true),
                ("chromium-browser", "New Tab - Chromium", false),
            ] {
                let address = window(session, class, title)?;
                pause(0.3);
                let seen = session.window(&address).ok_or("it closed")?;
                let as_ruled = seen["floating"] == floats && seen["pinned"] == floats;
                each!(&seen; "the rules alone float and pin only PiPs" => as_ruled)?;
            }
            clear(session)?;
            let few = gravity(session, "few-rules", FEW_RULES)?;
            let some = "discord popout, firefox pip, spotify mini-player";
            adoption(session, some).map_err(|e| format!("with fewer rules: {e}"))?;
            session.stop(few);
            clear(session)?;
            gravity(session, "gravity", "")?;
            let every =
                "chromium pip, discord popout, firefox pip, spotify mini-player, vesktop popout";
            let pips = adoption(session, every)?;
            let places: Vec<Place> = rest(session, &pips).into_values().collect();
            each!(&places; "every PiP is there" => places.len() == pips.len())?;
            let mut bars = layers(session, &["mios-topbar", "mios-dock", "mios-appmenu"]);
            bars.retain(|bar| bar[3] < 300.0);
            packed(&places, work_area(session), &bars, metric("rail_margin"))
        })
    }),
    ("a resized PiP snaps to its size limits", || {
        on(desktop, &[], |session| {
            let (seen, area) = sizes(session, "gravity", "")?;
            magnets(&seen, area, metric("rail_margin"), metric("min_width_px"))?;
            let (seen, _) = sizes(session, "no-magnets", NO_MAGNETS)?;
            let free = (seen[4][2] - seen[3][2]).abs() > 5.0;
            each!(seen;
                "without a smallest size it stays tiny" => seen[1][2] < 100.0,
                "without magnets it stays below the largest" => free
            )
        })
    }),
    ("PiPs stay above other windows and in place", || {
        on(desktop, &["grim"], |session| {
            let gravity_pid = gravity(session, "gravity", "")?;
            let (pips, _) = crowd(session, 6)?;
            let cover = stand_in_for(session, ("pipt-cover", "cover"), SLEEP, Some("0000ff"))?;
            act(session, &cover, "float", "action='enable'")?;
            pause(0.5);
            let mut before = rest(session, &pips);
            let first = pips[0].clone();
            let at = *before.get(&first).ok_or("the PiP closed")?;
            for mode in ["fullscreen", "maximized"] {
                screen(session, &cover, mode, "set")?;
                let during = moved(&sample(session, &pips, 3.0), &before, "");
                let seen = seen_at(session, mode, at, 0.0)?;
                screen(session, &cover, mode, "unset")?;
                let after = moved(&sample(session, &pips, 3.0), &before, "");
                each!((mode, seen, during, after);
                    "the PiP is seen above the other window" => seen == "red",
                    "no PiP moves while it is there" => during.is_empty(),
                    "no PiP moves when it returns" => after.is_empty()
                )?;
                before = rest(session, &pips);
            }
            let kept = unpinned(session, &first, &cover, at)?;
            let back = kept.0 && kept.1 == "red";
            each!(kept; "a PiP that lost its pin gets it back, on top" => back)?;
            act(session, &first, "pin", "action='enable'")?;

            // A floating window on top, away from every PiP: nothing is raised over it.
            put(session, &cover, "move", [600.0, 400.0])?;
            put(session, &cover, "resize", [80.0, 60.0])?;
            pause(0.3);
            act(session, &cover, "alter_zorder", "mode='top'")?;
            pause(1.0);
            let top = session.windows().pop().ok_or("no windows")?;
            each!(&top; "the PiPs are not raised again" => top["address"] == *cover)?;
            session.stop(gravity_pid);
            gravity(session, "not-above", NOT_ABOVE)?;
            let lost = unpinned(session, &first, &cover, at)?;
            each!(lost; "without keep_above the pin stays lost" => !lost.0)
        })
    }),
    ("a maximized or fullscreen PiP keeps its slot", || {
        on(desktop, &[], |session| {
            gravity(session, "gravity", "")?;
            let (pips, before) = crowd(session, SQUEEZE)?;
            let one = smallest(&before);
            for mode in ["maximized", "fullscreen"] {
                screen(session, &one, mode, "set")?;
                let seen = sample(session, &pips, 3.0);
                let place = *seen[0].get(&one).ok_or("the PiP closed")?;
                let held = seen.iter().all(|s| s.get(&one) == Some(&place));
                let window = session.window(&one).ok_or("the PiP closed")?;
                let area = work_area(session);
                let inside = mode != "maximized" || within(&place, area, 1);
                each!((mode, place, area);
                    "the daemon leaves it alone" => held && window["fullscreen"].as_i64() > Some(0),
                    "maximized, it is inside the work area" => inside
                )?;
                restore(session, &one, mode, &seen, &before)?;
            }
            Ok(())
        })
    }),
    ("the 3D room gives PiPs back unchanged", || {
        Host::here()?;
        needs_path(room_plugin())?;
        on(room_desktop, &[], |session| {
            gravity(session, "gravity", "")?;
            let (pips, before) = crowd(session, 6)?;
            room(session, 3.0)?;
            let one = pips[1].clone();
            let [x, y, ..] = before[&one];
            put(session, &one, "move", [x + 150.0, y + 40.0])?;
            pause(0.3);
            let dragged = slots(session, &pips);
            let seen = sample(session, std::slice::from_ref(&one), 2.0);
            let still = seen.iter().all(|s| s.get(&one) == Some(&dragged[&one]));
            each!((&before, &seen); "in the room a moved PiP is not pulled back" => still)?;
            let popout = window(session, "discord", "Discord Popout")?;
            let taken = || session.window(&popout).filter(managed);
            wait(3.0, taken).ok_or("in the room a Discord popout is not adopted")?;
            room(session, 2.0)?;
            clear(session)?;
            // A PiP maximized in the room, which is left before it is restored.
            let (pips, before) = crowd(session, SQUEEZE)?;
            let one = smallest(&before);
            let old = session.log("gravity").len();
            room(session, 3.0)?;
            screen(session, &one, "maximized", "set")?;
            pause(2.0);
            room(session, 2.0)?;
            let seen = sample(session, &pips, 2.5);
            restore(session, &one, "maximized", &seen, &before)?;
            let log = session.log("gravity");
            let resized = resizes(&log[old..]);
            each!(&resized; "the room's flights are not taken for a resize" => resized.is_empty())
        })
    }),
    ("the app drawer opens over a PiP without moving it", || {
        on(Plan::default, &["quickshell"], |session| {
            let shipped = gravity(session, "gravity", "")?;
            let pip = [window(session, "mios-pip-test", TITLE)?];
            let taken = || session.window(&pip[0]).filter(adopted);
            wait(4.0, taken).ok_or("the PiP is not adopted")?;
            // Wide and low, so that the drawer has to open over it.
            let [_, _, width, height] = rest(session, &pip)[&pip[0]];
            let wide = session.size().0 / 2.0;
            put(session, &pip[0], "resize", [wide, wide * height / width])?;
            let [left, _, _, height] = rest(session, &pip)[&pip[0]];
            let [_, top, _, room] = work_area(session);
            put(session, &pip[0], "move", [left, top + room - height])?;
            let (before, seen, after) = under_drawer(session, &pip)?;
            each!((&before, &seen, &after);
                "the PiP stays under the open drawer" => moved(&seen, &before, "").is_empty(),
                "the PiP is the same once it closed" => after == before
            )?;
            session.stop(shipped);
            gravity(session, "pane-is-a-bar", PANE_IS_A_BAR)?;
            let (before, seen, _) = under_drawer(session, &pip)?;
            let pushed = !moved(&seen, &before, "").is_empty();
            each!((&before, &seen); "a drawer taken for a bar pushes the PiP away" => pushed)
        })
    }),
];
