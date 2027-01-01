// AI-hint: The live row of the notifications: one session in which the glass blob grows out of the status island, stacks, melts back, takes clicks and survives malformed messages, on a desk and a phone output. Also rows for its judgements on drawn pictures and made-up states.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/shell.rs, usr/share/mios/quickshell/Notifications.qml, usr/share/mios/quickshell/NotifModel.qml, usr/share/mios/quickshell/Emerge.qml, usr/share/mios/quickshell/EdgeReveal.qml, usr/share/mios/mios.toml, src/mios-rs/mios-tests/src/dock_and_shell_qml/islands.rs
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

const DESK: &str = "HEADLESS-DESK";
const PHONE: &str = "HEADLESS-PHONE";
/// The rows from the top of the desk output that pictures show.
const TOP: f64 = 300.0;
/// The morph's length, in ms, where its steps are looked at.
const SLOW: u32 = 1200;

// What the steps decide from.

/// x, y, width and height.
type Place = [f64; 4];
fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}
fn place(one: &Value) -> Place {
    ["x", "y", "width", "height"].map(|key| number(&one[key]))
}
fn middle([x, y, width, height]: Place) -> [f64; 2] {
    [x + width / 2.0, y + height / 2.0]
}
fn near(a: f64, b: f64, off: f64) -> bool {
    (a - b).abs() <= off
}
fn same(a: Place, b: Place, off: f64) -> bool {
    a.iter().zip(b).all(|(a, b)| near(*a, b, off))
}
/// An output's trace from the last change of this kind on: opening, changing, melting or rest.
fn since<'a>(view: &'a Value, event: &str) -> &'a [Value] {
    let trace = view["trace"].as_array().map_or(&[][..], Vec::as_slice);
    let start = trace.iter().rposition(|one| one["event"] == event);
    &trace[start.unwrap_or(trace.len())..]
}
/// Where the blob was at one moment of the trace.
fn blob(moment: &Value) -> Place {
    ["x", "y", "w", "h"].map(|key| number(&moment[key]))
}
/// The blob's first moment in the last opening.
fn first(view: &Value) -> Value {
    since(view, "opening").first().cloned().unwrap_or_default()
}
/// The moments of the last melt. It only shrinks, and ends in the island.
fn melt(view: &Value) -> Fallible<Vec<&Value>> {
    let moving = |one: &&Value| one["open"] == false && one["event"].is_null();
    let moments: Vec<_> = since(view, "melting").iter().filter(moving).collect();
    let steps: Vec<f64> = moments.iter().map(|one| number(&one["p"])).collect();
    each!(steps;
        "the melt ends in the island" => steps.last() == Some(&0.0),
        "the melt never grows" => steps.is_sorted_by(|a, b| a >= b)
    )?;
    Ok(moments)
}
fn titles(view: &Value) -> Vec<&str> {
    let cards = view["cards"].as_array().into_iter().flatten();
    cards.filter_map(|card| card["title"].as_str()).collect()
}
/// Signal, notification and its action or reason, from what dbus-monitor wrote.
fn signals(log: &str) -> Vec<(&str, u64, &str)> {
    let one = r#"member=(ActionInvoked|NotificationClosed)\n\s+uint32 (\d+)\n\s+(?:string "([^"]*)"|uint32 (\d+))"#;
    let one = Regex::new(one).unwrap();
    let all = one.captures_iter(log).map(|found| {
        let text = |i| found.get(i).map(|text| text.as_str());
        let last = text(3).or(text(4)).unwrap();
        (text(1).unwrap(), text(2).unwrap().parse().unwrap(), last)
    });
    all.collect()
}
/// What the shell complained about, without its remarks on malformed notifications and on what every output registers.
fn faults(log: &str) -> BTreeSet<String> {
    let fine = "quickshell.service.notifications|propertyCache|Handler was registered but will not be used|\
        QML AppMenu at|qs:@/qs/AppMenu.qml";
    let words = "TypeError|ReferenceError|SyntaxError|Error:|Cannot read|is not a function|is not defined|\
        Unable to assign|Cannot assign|failed to load|is not a type|Notifications|NotifModel|Binding loop";
    let ours = |line: &&str| !fine.split('|').any(|fine| line.contains(fine));
    let ours: Vec<&str> = log.lines().filter(ours).collect();
    complaints(&ours.join("\n"), &Vec::from_iter(words.split('|')))
}

fn part(picture: &Picture, place: Place) -> Picture {
    let [x, y, width, height] = place.map(|n| n.max(0.0) as usize);
    picture.part(x, y, width, height)
}
/// Where two pictures clearly differ inside a place: the share of it, and the left, top, right and bottom end.
fn changed(old: &Picture, new: &Picture, inside: Place) -> (f64, Option<Place>) {
    let (old, new) = (part(old, inside), part(new, inside));
    let pairs = old.pixels().zip(new.pixels());
    let differ = pairs.map(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > 24));
    let spots = differ.enumerate().filter(|(_, differs)| *differs);
    let spots: Vec<[f64; 2]> = spots
        .map(|(i, _)| [i % old.width, i / old.width].map(|n| n as f64))
        .collect();
    let end = |axis: usize, side: fn(f64, f64) -> f64| {
        let along = spots.iter().map(|spot| spot[axis] + inside[axis].trunc());
        along.reduce(side)
    };
    let ends = || {
        let (left, top) = (end(0, f64::min)?, end(1, f64::min)?);
        Some([left, top, end(0, f64::max)? + 1.0, end(1, f64::max)? + 1.0])
    };
    let all = (old.width * old.height).max(1) as f64;
    (spots.len() as f64 / all, ends())
}
fn grey([r, g, b]: [f64; 3]) -> f64 {
    0.299 * r + 0.587 * g + 0.114 * b
}
/// How much a picture's pixels stand out from their neighbours, and how far they spread around the average.
fn detail(picture: &Picture) -> [f64; 2] {
    let wide = picture.width;
    let all: Vec<f64> = picture.pixels().map(|p| grey(p.map(f64::from))).collect();
    let inner = (0..all.len()).filter(|i| {
        let (x, y) = (i % wide, i / wide);
        x > 0 && x + 1 < wide && y > 0 && y + 1 < picture.height
    });
    let stands_out = |i: usize| {
        let around = all[i - 1] + all[i + 1] + all[i - wide] + all[i + wide];
        (4.0 * all[i] - around).abs().min(128.0)
    };
    let mean = |values: Vec<f64>| values.iter().sum::<f64>() / values.len().max(1) as f64;
    let average = mean(all.clone());
    let spread = mean(all.iter().map(|v| (v - average).powi(2)).collect()).sqrt();
    [mean(inner.map(stands_out).collect()), spread]
}
/// How much lighter a card's top edge is than its middle, over one plain backdrop.
fn edge_light(picture: &Picture, [x, y, width, height]: Place, radius: f64) -> f64 {
    let (left, wide) = ((x + width / 2.0).trunc(), width / 2.0 - radius - 20.0);
    let light = |y: f64, rows: f64| grey(part(picture, [left, y.trunc(), wide, rows]).mean());
    let top = (1..7).map(|deep| light(y + f64::from(deep), 1.0));
    top.fold(0.0, f64::max) - light(y + height / 2.0 - 2.0, 4.0)
}
/// How a card looks: the detail of the busy window behind it and the share of that left in the card, how far its light
/// spreads, and how lit its top edge is over an empty desktop.
type Look = [f64; 4];
fn glassy([behind, left, spread, edge]: Look) -> Check {
    each!((behind, left, spread, edge);
        "the window behind the card is busy" => behind > 10.0,
        "it is frosted behind the card" => left < 0.3,
        "the card is no flat colour" => spread > 2.0,
        "the card's top edge is lit" => edge > 5.0
    )
}
fn without_glass([behind, left, _, edge]: Look) -> Check {
    each!((behind, left, edge);
        "the window behind the card is busy" => behind > 10.0,
        "without glass the window behind shows sharp" => left > 0.5,
        "without glass no edge is lit" => edge < 3.0
    )
}

// The desktop.

/// The shells whose QML is changed: a name, the file, a text in it and what takes its place.
fn variants() -> [(&'static str, &'static str, &'static str, String); 2] {
    let layers = "desktop hyprland hyprglass config layers exclude_namespaces";
    let excluded = setting(&Vec::from_iter(layers.split(' ')))
        .as_str()
        .unwrap();
    let bare = excluded.rsplit(',').find(|name| !name.is_empty()).unwrap();
    let island =
        "MiOS.PanelWindow { screen: modelData; shellState: workspaceState; reveal: edgeReveal }";
    let layer = "layerNamespace: \"mios-notifications\"";
    let bare = format!("layerNamespace: {bare:?}");
    [
        ("no-island", "Config.qml", island, String::new()),
        ("no-glass", "NotifModel.qml", layer, bare),
    ]
}
fn stage_variants(folder: &Path) -> Check {
    let shell = repo().join("usr/share/mios/quickshell");
    for (name, file, old, new) in variants() {
        let to = folder.join(name);
        // One file is a link to a place outside the shell's folder.
        let copy = run("cp").args(["-rL".as_ref(), shell.as_os_str(), to.as_os_str()]);
        copy.ok()?;
        let whole = fs::read_to_string(to.join(file))?;
        has(&whole, &[old])?;
        write(&to.join(file), &whole.replace(old, &new));
    }
    Ok(())
}

/// A notification as an app sends it; it stays until dismissed unless `timeout` (ms) is set.
#[derive(Default)]
struct Note<'a> {
    title: &'a str,
    body: &'a str,
    /// Identifiers and texts in turn.
    actions: &'a [&'a str],
    /// None, or as gdbus takes them: {'urgency': <byte 2>}.
    hints: &'a str,
    timeout: u32,
    replaces: u64,
}
fn note<'a>(title: &'a str, body: &'a str) -> Note<'a> {
    Note {
        title,
        body,
        ..Note::default()
    }
}
impl<'a> Note<'a> {
    fn actions(self, actions: &'a [&'a str]) -> Note<'a> {
        Note { actions, ..self }
    }
    fn hints(self, hints: &'a str) -> Note<'a> {
        Note { hints, ..self }
    }
    fn timeout(self, timeout: u32) -> Note<'a> {
        Note { timeout, ..self }
    }
}

/// The session: a desk and a phone output, a busy window on the desk, and one shell on a bus without other services.
struct Desk {
    s: Session,
    program: String,
    shell: Shell,
    pointer: Pointer,
}
impl Desk {
    fn open() -> Fallible<Desk> {
        let program = quickshell()?;
        needs(&["alacritty", "grim", "dbus-daemon", "dbus-monitor", "gdbus"])?;
        let glass = format!("{:?}", plugin("hyprglass")?);
        let resolver = super::program("/usr/bin/mios-toml-get")?;
        let plan = Plan::default().set("desktop.hyprland.hyprglass", "path", &glass);
        let mut s = plan.open()?;
        let pointer = Pointer::build(&s.out)?;
        desktop_is_up(&s)?;
        let mut outputs = json!({});
        for (name, mode, at, scale) in [
            (DESK, "1920x1080", "0x2000", 1.0),
            (PHONE, "1100x2080", "4000x2000", 2.5),
        ] {
            s.add_output(name, mode, at, scale)?;
            let placed = || {
                let one = s.output(name);
                let size = format!("{}x{}", one["width"], one["height"]);
                size == mode && one["scale"] == scale
            };
            until(10.0, &format!("{name} is {mode} at {scale}"), placed)?;
            let (width, height) = extent(&s.output(name));
            outputs[name] = json!({"mobile": name == PHONE, "origin": "remote", "logical_width": width as u32,
                "logical_height": height as u32, "scale": scale, "applied_scale": scale});
        }
        let config = json!({"enabled": true, "gaps_out_px": 6, "hyprbars_tab": "mobile", "app_menu": true,
            "island_motion": "fadeIn", "island_hold": ["windowsOut", "fadeOut"], "window_controls": []});
        let mobile =
            json!({"version": 1, "hyprbars_tabs": true, "outputs": outputs, "config": config});
        write(&s.out.join("mobile.json"), &mobile.to_string());
        write(&s.out.join("appmenu.json"), "{}");
        fs::create_dir(s.out.join("config"))?;
        stage_variants(&s.out)?;
        // Only the notifications' settings are this test's own.
        let own = s.out.join("notifications.json");
        let (own, resolver) = (own.display(), resolver.display());
        let resolver = format!(
            "#!/bin/sh\nif [ \"$1\" = --section ] && [ \"$2\" = desktop.notifications ]; then cat {own}; exit 0; fi\n\
             exec {resolver} \"$@\"\n"
        );
        stand_in(&s.out, "toml-get", &resolver);
        bare_bus(&mut s)?;
        s.host.env.remove("QT_QPA_PLATFORMTHEME");
        for (name, value) in [("NO_AT_BRIDGE", "1"), ("GTK_USE_PORTAL", "0")] {
            s.host.env.insert(name.into(), value.into());
        }
        for rule in [
            r#"name = "ntfisl-bg", match = {class = "^(ntfisl\\.bg)$"}, float = true, size = "1800 1000", move = "60 50""#,
            r#"name = "ntfisl-pfloat", match = {class = "^(ntfisl\\.pfloat)$"}, float = true, size = "200 300", move = "40 60""#,
        ] {
            s.eval(&format!("hl.window_rule({{{rule}}})"))?;
        }
        let shell = Shell::new("none", &program, "");
        Ok(Desk {
            s,
            program,
            shell,
            pointer,
        })
    }
    /// Has this shell run: "shell" is the shipped one, the others are [`variants`].
    fn show(&mut self, name: &str) -> Check {
        if self.shell.name == name && !shells(&self.s.runtime).is_empty() {
            return Ok(());
        }
        let own = |file: &str| self.s.out.join(file).display().to_string();
        let file = match name {
            "shell" => qml("Config.qml"),
            _ => own(&format!("{name}/Config.qml")),
        };
        // The person's settings are neither read nor written.
        self.shell = Shell::new(name, &self.program, &file)
            .env("XDG_CONFIG_HOME", own("config"))
            .env("MIOS_USER_TOML", own("config/mios.toml"))
            .env("MIOS_MOBILE_OUTPUTS_JSON", own("mobile.json"))
            .env("MIOS_APPMENU_JSON", own("appmenu.json"))
            .env("MIOS_TOML_GET", own("toml-get"));
        self.configure(0, 4);
        let ready = |state: &Value| {
            let drawn = |output| named(&state["views"], "output", output).is_object();
            state["loaded"] == true && drawn(DESK) && drawn(PHONE)
        };
        self.shell
            .start(&mut self.s, &["notifications", "state"], ready)
            .map(drop)
    }
    /// Writes the shell's settings: the morph's length (0 for the shipped one) and how many cards show.
    fn configure(&self, morph: u32, most: u32) {
        let all = json!({"position": "island", "timeout_ms": 5000, "max_visible": most, "width_px": 0,
            "morph_ms": morph, "image_max_height_px": 120, "body_max_lines": 6, "actions_max": 6, "do_not_disturb": false});
        write(&self.s.out.join("notifications.json"), &all.to_string());
    }
    fn set(&self, morph: u32, most: u32) -> Check {
        self.configure(morph, most);
        self.call(&["reload"]);
        until(5.0, "the shell has read its settings", || {
            let now = &self.call(&["state"])["config"];
            now["max_visible"] == most && (now["morph_ms"] == SLOW) == (morph == SLOW)
        })
    }
    fn call(&self, call: &[&str]) -> Value {
        self.shell
            .ask(&self.s, &[&["notifications"], call].concat())
    }
    fn view(&self, output: &str) -> Value {
        named(&self.call(&["state"])["views"], "output", output)
    }
    /// Waits for an output's notifications to be as wanted.
    fn until(
        &self,
        output: &str,
        seconds: f64,
        what: &str,
        holds: impl Fn(&Value) -> bool,
    ) -> Fallible<Value> {
        let mut last = Value::Null;
        let found = wait(seconds, || {
            last = self.view(output);
            holds(&last).then(|| last.clone())
        });
        let lost = || {
            last["trace"] = Value::Null;
            format!("not in {seconds} s: {what} on {output}; seen: {last}").into()
        };
        found.ok_or_else(lost)
    }
    /// Waits until the blob rests with these cards.
    fn rest(&self, output: &str, seconds: f64, wanted: &[&str]) -> Fallible<Value> {
        let what = format!("the cards {wanted:?} rest");
        self.until(output, seconds, &what, |view| {
            view["phase"] == "rest" && titles(view) == wanted
        })
    }
    /// Sends a notification and waits until it rests as the only one; gives its number and the view.
    fn card(&self, output: &str, note: Note) -> Fallible<(u64, Value)> {
        let title = note.title;
        let id = self.notify(note)?;
        Ok((id, self.rest(output, 5.0, &[title])?))
    }
    fn gone(&self, output: &str, seconds: f64) -> Fallible<Value> {
        self.until(output, seconds, "the blob is gone", |view| {
            view["active"] == false && view["visible"] == false
        })
    }
    fn dismiss(&self) -> Check {
        self.call(&["dismissAll"]);
        self.gone(DESK, 6.0)?;
        self.gone(PHONE, 6.0).map(drop)
    }
    fn focus(&self, output: &str) -> Check {
        self.s
            .dispatch(&format!("focus({{monitor = \"{output}\"}})"))?;
        pause(0.3);
        Ok(())
    }
    /// The same start for every step: the shipped shell and settings, the busy window alone, nothing shown.
    fn fresh(&mut self) -> Check {
        self.show("shell")?;
        self.set(0, 4)?;
        self.call(&["dnd", "false"]);
        for class in ["ntfisl.phone", "ntfisl.pfloat", "ntfisl.fs"] {
            self.close(class)?;
        }
        self.focus(DESK)?;
        if self.s.window("ntfisl.bg").is_none() {
            self.window("ntfisl.bg")?;
        }
        self.park()?;
        self.dismiss()
    }
    /// Moves the pointer off every notification: one under it does not expire.
    fn park(&self) -> Check {
        let output = self.s.output(DESK);
        self.point([3.0, extent(&output).1 - 3.0], "hover")
    }
    fn point(&self, at: [f64; 2], how: &str) -> Check {
        self.pointer.enter(&self.s, &self.s.output(DESK), at, how)?;
        pause(0.3);
        Ok(())
    }
    /// Opens a window full of text; gives its address.
    fn window(&mut self, class: &str) -> Fallible<String> {
        let script = r#"i=0; while [ $i -lt 90 ]; do printf '%02d #### ==== notify island glass backdrop ~/mios $ ls -la //// |||| oooo XXXX ++++ .... #### MMMM wwww\n' $i; i=$((i+1)); done; exec sleep 3600"#;
        let address = self.s.terminal(class, class, script)?;
        pause(1.0);
        Ok(address)
    }
    fn close(&self, class: &str) -> Check {
        let Some(window) = self.s.window(class) else {
            return Ok(());
        };
        let address = window["address"].as_str().unwrap_or_default();
        self.s.act(address, "close({W})")?;
        until(5.0, &format!("{class} closes"), || {
            self.s.window(class).is_none()
        })?;
        pause(1.0);
        Ok(())
    }
    /// Calls the notification service as an app does.
    fn service(&self, method: &str) -> Command {
        let mut call = self.s.command("gdbus");
        let service =
            "call --session -d org.freedesktop.Notifications -o /org/freedesktop/Notifications -m";
        call.args(service.split(' '));
        call.arg(format!("org.freedesktop.Notifications.{method}"));
        call
    }
    fn message(&self, note: &Note) -> Command {
        let (replaces, timeout) = (note.replaces.to_string(), note.timeout.to_string());
        let actions = json!(note.actions).to_string();
        let hints = if note.hints.is_empty() {
            "{}"
        } else {
            note.hints
        };
        let mut call = self.service("Notify");
        call.args(["MiOS test", &replaces, "", note.title, note.body]);
        call.args([&actions, hints, &timeout]);
        call
    }
    /// Sends a notification and gives its number.
    fn notify(&self, note: Note) -> Fallible<u64> {
        let told = self.message(&note).output()?;
        let answer = String::from_utf8_lossy(&told.stdout);
        let number = Regex::new(r"uint32 (\d+)")?.captures(&answer);
        let why = String::from_utf8_lossy(&told.stderr);
        Ok(number.ok_or(format!("{:?} was not taken: {why}", note.title))?[1].parse()?)
    }
    /// Does this while the service's signals are written down; gives its answer and what was written.
    fn signals<T>(&mut self, during: impl FnOnce(&Desk) -> Fallible<T>) -> Fallible<(T, String)> {
        let mut monitor = self.s.command("dbus-monitor");
        monitor.args(["--session", SIGNALS]);
        let monitor = self.s.start("signals", &mut monitor)?;
        pause(0.4);
        let answer = during(self);
        pause(0.3);
        self.s.stop(monitor);
        Ok((answer?, self.s.log("signals")))
    }
    /// Where the notification surfaces of an output are, in the compositor's view.
    fn surfaces(&self, output: &str) -> Vec<Place> {
        let (at, all) = (place(&self.s.output(output)), self.s.json("layers"));
        let all = layers(&all[output], &["mios-notifications"]).into_iter();
        all.map(|[x, y, w, h]| [x - at[0], y - at[1], w, h])
            .collect()
    }
    fn has_island(&self, output: &str) -> bool {
        let names = ["mios-topbar", "mios-topbar-remote"];
        !layers(&self.s.json("layers")[output], &names).is_empty()
    }
    /// The top rows of an output, as [`Desk::grab`] takes them, and how wide they are.
    fn top(&self, output: &str, rows: f64) -> (String, f64) {
        let output = self.s.output(output);
        let (x, y, width) = (&output["x"], &output["y"], extent(&output).0);
        (format!("{x},{y} {width}x{rows}"), width)
    }
    /// A picture with one pixel for each logical one. It asks the compositor nothing, to be quick; a name keeps it.
    fn grab(&self, area: &str, name: &str) -> Fallible<Picture> {
        let mut grim = self.s.command("grim");
        let taken = grim
            .args(["-s", "1", "-t", "ppm", "-g", area, "-"])
            .output()?;
        if !name.is_empty() {
            fs::write(self.s.out.join(format!("{name}.ppm")), &taken.stdout)?;
        }
        Picture::read(&taken.stdout)
    }
    /// Sends a notification and takes pictures for this long, each with its time in ms.
    fn film(&mut self, area: &str, seconds: f64, note: Note) -> Fallible<Vec<(f64, Picture)>> {
        let mut message = self.message(&note);
        self.s.start("message", &mut message)?;
        let (start, mut film) = (Instant::now(), Vec::new());
        while start.elapsed().as_secs_f64() < seconds {
            let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
            film.push((now.as_secs_f64() * 1000.0, self.grab(area, "")?));
        }
        Ok(film)
    }
}
const SIGNALS: &str = "type='signal',interface='org.freedesktop.Notifications'";

// The steps.

fn grows_out_of_the_island(d: &mut Desk) -> Check {
    let rule =
        d.s.ask("tostring(rawget(_G, 'mios_notifications_no_anim'))");
    each!(rule; "the shell has set its no_anim layer rule" => rule.contains("HL.LayerRule"))?;
    d.set(SLOW, 4)?;
    let (area, width) = d.top(DESK, TOP);
    let base = &d.grab(&area, "morph-before")?;
    let note = note("MiOS test morph", "Grows out of the island.").timeout(2500);
    let film = d.film(&area, 2.4, note)?;
    // Asked before the pictures are judged: that takes longer than the blob stays.
    let (views, surfaces) = (d.call(&["state"])["views"].clone(), d.surfaces(DESK));
    let [v, phone] = [DESK, PHONE].map(|output| named(&views, "output", output));
    let (island, card, start) = (place(&v["island"]), place(&v["to"]), first(&v));
    let radius = [&start["r"], &v["island"]["radius"], &v["to_radius"]].map(number);
    each!((&start, &v["island"]);
        "it starts in the island's place" => number(&start["p"]) < 0.01 && same(blob(&start), island, 2.0),
        "it starts with the island's corners" => near(radius[0], radius[1], 0.5)
    )?;
    let bottom = island[1] + island[3];
    let of = |path: &[&str]| setting(path).as_integer().unwrap() as f64;
    let gap = of(&["theme", "shell", "edge_margin_px"]);
    let rounding = of(&["desktop", "hyprland", "config", "decoration", "rounding"]);
    each!((card, island, &v["gap"], radius);
        "the card is centred under the island" => near(middle(card)[0], middle(island)[0], 1.0),
        "one edge margin is between them" => v["gap"] == gap && near(card[1], bottom + gap, 1.0),
        "the card has the desktop's corners" => near(radius[2], rounding, 0.5)
    )?;
    let on_path = [0, 1, 2].map(|i| number(&start["box"][i]));
    let holds = on_path[0] <= island[0] + 1.0
        && on_path[1] <= island[1] + 1.0
        && on_path[0] + on_path[2] >= island[0] + island[2] - 1.0;
    each!((on_path, &surfaces, card, island);
        "the moving surface holds the island" => holds,
        "at rest the one surface is the card" => surfaces.len() == 1 && same(surfaces[0], card, 1.5)
    )?;

    // In pictures: the blob is first seen as the island. The glass's light reaches a few pixels past its edge.
    let parts = |inside| {
        film.iter()
            .filter_map(move |(_, shot)| changed(base, shot, inside).1)
    };
    let whole = [0.0, 0.0, width, TOP];
    let covers = |(_, shot): &&(f64, Picture)| changed(base, shot, island).0 > 0.12;
    let (_, early) = film
        .iter()
        .find(covers)
        .ok_or("the blob never covered the island")?;
    let [left, top, right, end] = changed(base, early, whole).1.unwrap();
    let inside = left >= island[0] - 6.0
        && right <= island[0] + island[2] + 6.0
        && top >= island[1] - 6.0
        && end <= bottom + 6.0;
    each!(([left, top, right, end], island); "it is first seen as the island" => inside)?;
    let below = [0.0, bottom + 2.0, width, TOP];
    let lowest = parts(below).map(|ends| ends[3]).fold(0.0, f64::max);
    each!((lowest, card); "it grows down to the card's end" => lowest >= card[1] + card[3] - 6.0)?;
    let mut opening = since(&v, "opening").iter();
    let rested = opening
        .find(|one| one["event"] == "rest")
        .ok_or("the blob never rested")?;
    let rested = number(&rested["t"]) + 100.0;
    let settled = film.iter().find(|(at, _)| *at > rested);
    let (_, settled) = settled.ok_or("no picture of the settled card")?;
    let [left, _, right, _] = changed(base, settled, below).1.ok_or("no card is seen")?;
    // Rounded corners hide the exact ends.
    let wide = near(left, card[0], 12.0) && near(right, card[0] + card[2], 12.0);
    each!((left, right, card); "the card is seen in its place" => wide)?;
    let corner = [width - 420.0, 0.0, 420.0, TOP];
    let aside = parts(corner).next();
    each!(aside; "nothing is ever seen at the top right" => aside.is_none())?;
    ensure(phone.is_object(), "the phone output is looked at", &phone)?;
    for other in views.as_array().into_iter().flatten() {
        let still =
            other["cards"] == json!([]) && other["progress"] == 0 && other["visible"] == false;
        let what = format!("nothing shows on {}", other["output"]);
        ensure(other["output"] == DESK || still, &what, &other["cards"])?;
    }

    let v = d.gone(DESK, 8.0)?;
    let moments = melt(&v)?;
    // The last moment before it is the island again.
    let last = blob(moments[moments.len().saturating_sub(2)]);
    let reach = bottom + 0.25 * (card[1] + card[3] - bottom) + 2.0;
    let after = changed(base, &d.grab(&area, "morph-after")?, below).1;
    each!((last, reach, after);
        "it melts into the island" => last[1] + last[3] < reach,
        "it leaves nothing behind" => after.is_none()
    )
}
fn stacks(d: &mut Desk) -> Check {
    let [one, two, three] = ["one", "two", "three"].map(|n| format!("MiOS test stack {n}"));
    let (_, v1) = d.card(DESK, note(&one, "first"))?;
    d.notify(note(&two, "second"))?;
    let v2 = d.rest(DESK, 5.0, &[&one, &two])?;
    let height = |of: &Value| number(&of["height"]);
    let top = |i: usize| number(&v2["cards"][i]["hits"]["card"]["y"]);
    let [first, second] = [0, 1].map(|i| height(&v2["cards"][i]));
    let glass = [&v1, &v2].map(|view| height(&view["glass"]));
    each!((glass, first, second, top(0), top(1), &v1["to"], &v2["to"]);
        "one surface holds both" => d.surfaces(DESK).len() == 1,
        "the blob keeps its top" => v2["to"]["y"] == v1["to"]["y"],
        "it is as high as both cards" => near(glass[1], first + second, 1.0) && glass[1] > glass[0],
        "the second is right under the first" => near(top(1), top(0) + first, 1.0)
    )?;
    d.grab(&d.top(DESK, TOP).0, "stack")?;
    d.set(0, 2)?;
    d.notify(note(&three, "third"))?;
    let v = d.rest(DESK, 4.0, &[&two, &three])?;
    each!(v["live"]; "with room for two the oldest leaves" => v["live"] == 2)
}
fn closes_one_by_one(d: &mut Desk) -> Check {
    let [a, b] = ["MiOS test close A", "MiOS test close B"];
    let first = d.notify(note(a, "stays"))?;
    let second = d.notify(note(b, "closed by its cross"))?;
    let v = d.rest(DESK, 5.0, &[a, b])?;
    let (_, told) = d.signals(|d| {
        d.point(middle(place(&v["cards"][1]["hits"]["close"])), "click")?;
        let v = d.rest(DESK, 4.0, &[a])?;
        each!(v["progress"]; "the blob stays for the card that is left" => v["progress"] == 1)?;
        d.service("CloseNotification")
            .arg(first.to_string())
            .output()?;
        melt(&d.gone(DESK, 4.0)?).map(drop)
    })?;
    let told = signals(&told);
    each!(told;
        "the person dismissed the second" => told.contains(&("NotificationClosed", second, "2")),
        "the app closed the first" => told.contains(&("NotificationClosed", first, "3"))
    )
}
fn runs_actions(d: &mut Desk) -> Check {
    let (ids, told) = d.signals(|d| {
        let actions = "default Open open Open edit Edit copy Copy".split(' ');
        let actions = Vec::from_iter(actions);
        let saved = note("MiOS test actions", "Screenshot saved").actions(&actions);
        let (edited, v) = d.card(DESK, saved)?;
        let buttons = &v["cards"][0]["hits"]["actions"];
        let three = buttons.as_array().map(Vec::len) == Some(3);
        each!(buttons; "all but the default action are buttons" => three)?;
        d.point(middle(place(&named(buttons, "id", "edit"))), "click")?;
        d.gone(DESK, 4.0)?;
        let plain = note("MiOS test default", "click the card").actions(&["default", "Open"]);
        let (opened, v) = d.card(DESK, plain)?;
        let [x, y, _, height] = place(&v["cards"][0]["hits"]["card"]);
        d.point([x + 30.0, y + height - 12.0], "click")?;
        d.gone(DESK, 4.0)?;
        Ok([edited, opened])
    })?;
    let told = signals(&told);
    each!(told;
        "a button runs its action" => told.contains(&("ActionInvoked", ids[0], "edit")),
        "the card runs the default action" => told.contains(&("ActionInvoked", ids[1], "default"))
    )?;
    let (replaces, _) = d.card(DESK, note("MiOS test replace", "before"))?;
    let new = "MiOS test replace (updated)";
    let id = d.notify(Note {
        replaces,
        ..note(new, "after")
    })?;
    let v = d.until(DESK, 3.0, "the card is updated", |v| titles(v) == [new])?;
    let body = &v["cards"][0]["body"];
    each!((replaces, id, body);
        "a replacement changes its card in place" => id == replaces && *body == "after"
    )
}
fn keeps_critical_ones(d: &mut Desk) -> Check {
    let title = "MiOS test critical";
    let critical = note(title, "stays").hints("{'urgency': <byte 2>}");
    d.notify(critical.timeout(400))?;
    d.notify(note("MiOS test normal", "goes").timeout(600))?;
    pause(2.5);
    let v = d.view(DESK);
    each!(v["cards"];
        "only the critical one stays" => titles(&v) == [title],
        "it is marked critical" => v["cards"][0]["critical"] == true
    )?;
    d.call(&["dnd", "true"]);
    d.notify(note("MiOS test dnd", "hidden"))?;
    pause(0.8);
    let v = d.view(DESK);
    each!(v["cards"]; "do not disturb hides another normal one" => titles(&v) == [title])
}
/// How this shell's card looks.
fn look(d: &mut Desk, name: &str) -> Fallible<Look> {
    d.fresh()?;
    d.show(name)?;
    d.dismiss()?;
    let (area, _) = d.top(DESK, TOP);
    let base = d.grab(&area, "")?;
    let shown = |d: &Desk, title: &str, body: &str| -> Fallible<(Value, Picture)> {
        let (_, v) = d.card(DESK, note(title, body))?;
        pause(0.4);
        let shot = d.grab(&area, &format!("{title} {name}"))?;
        Ok((v["glass"].clone(), shot))
    };
    let (glass, shot) = shown(d, "MiOS test glass", "")?;
    // Right of the title and left of the cross.
    let [x, y, width, height] = place(&glass);
    let free = [x + 150.0, y + 8.0, width - 194.0, height - 16.0];
    let [[behind, _], [left, spread]] = [&base, &shot].map(|one| detail(&part(one, free)));
    d.dismiss()?;
    // Over no window the backdrop is even.
    d.close("ntfisl.bg")?;
    let (glass, shot) = shown(d, "MiOS test edge", "a\nb\nc\nd")?;
    let edge = edge_light(&shot, place(&glass), number(&glass["radius"]));
    Ok([behind, left / behind, spread, edge])
}
fn is_glass(d: &mut Desk) -> Check {
    glassy(look(d, "shell")?)?;
    without_glass(look(d, "no-glass")?)
}
fn takes_input_only_in_the_blob(d: &mut Desk) -> Check {
    let (_, v) = d.card(DESK, note("MiOS test input", "only the blob takes input"))?;
    let (card, surfaces) = (place(&v["to"]), d.surfaces(DESK));
    let end = card[1] + card[3];
    let ends = surfaces.len() == 1 && near(surfaces[0][1] + surfaces[0][3], end, 1.5);
    each!((&surfaces, card); "the surface ends with the card" => ends)?;
    // The bottom left corner of the surface is outside the round glass; the busy window is under it.
    for (at, taken) in [([card[0] + 2.0, end - 2.0], false), (middle(card), true)] {
        d.focus(PHONE)?;
        d.point(at, "hover")?;
        let active = d.s.json("activewindow");
        let (hovered, below) = (
            d.view(DESK)["hovered"] == true,
            active["class"] == "ntfisl.bg",
        );
        let what = format!("it is {taken} that the blob takes the pointer at {at:?}");
        ensure(
            hovered == taken && below != taken,
            &what,
            (hovered, &active["class"]),
        )?;
    }
    Ok(())
}
fn grows_on_a_phone(d: &mut Desk) -> Check {
    d.focus(PHONE)?;
    d.window("ntfisl.phone")?;
    d.window("ntfisl.pfloat")?;
    d.focus(PHONE)?;
    let still = || {
        let now = d.shell.ask(&d.s, &["mobile", "state"])["island"].clone();
        let still = now["animating"] == false && number(&now["px"]["width"]) > 0.0;
        still.then(|| place(&now["px"]))
    };
    let island = wait(8.0, still).ok_or("the phone's island does not come to rest")?;
    let (area, width) = d.top(PHONE, 360.0);
    let off = (middle(island)[0] - width / 2.0).abs();
    each!((island, width); "the island is beside the middle" => off > 20.0)?;
    let base = d.grab(&area, "")?;
    let sent = note("MiOS test phone", "Grows from the mobile island.");
    let (_, v) = d.card(PHONE, sent.actions(&["open", "Open", "edit", "Edit"]))?;
    let (start, card, surfaces) = (blob(&first(&v)), place(&v["to"]), d.surfaces(PHONE));
    each!((start, island, card, &surfaces);
        "it starts in the island's place" => same(start, island, 2.0),
        "the card is in the middle of the phone" => near(middle(card)[0], width / 2.0, 1.0),
        "the card keeps the margins" => card[0] >= 7.5 && card[0] + card[2] <= width - 7.5,
        "the one surface is the card" => surfaces.len() == 1 && same(surfaces[0], card, 1.5)
    )?;
    let least = setting(&["desktop", "hyprland", "hyprbars", "mobile", "touch_target"]);
    let least = least.as_integer().unwrap() as f64 - 0.5;
    let hits = &v["cards"][0]["hits"];
    let buttons = hits["actions"].as_array().ok_or("no buttons")?;
    let large = |hit: &Value| place(hit)[2..].iter().all(|side| *side >= least);
    let all = buttons.len() == 2 && buttons.iter().chain([&hits["close"]]).all(large);
    each!(hits; "a finger can hit every button" => all)?;
    let end = (card[1] + card[3]).min(360.0);
    let inner = [
        card[0] + 6.0,
        card[1] + 6.0,
        card[2] - 12.0,
        end - card[1] - 12.0,
    ];
    let (covered, _) = changed(&base, &d.grab(&area, "phone")?, inner);
    let desk = &d.view(DESK)["cards"];
    each!((covered, desk);
        "the card is seen" => covered > 0.15,
        "the desk shows none" => *desk == json!([])
    )
}
fn shows_over_a_fullscreen_window(d: &mut Desk) -> Check {
    let window = d.window("ntfisl.fs")?;
    pip::screen(&d.s, &window, "fullscreen", "set")?;
    pause(1.5);
    let hidden = |d: &Desk| {
        let v = d.view(DESK);
        let shown = [&v["island"]["shown"], &v["reveal"]["island_shown"]];
        let hidden = shown.iter().all(|shown| **shown == false) && !d.has_island(DESK);
        each!((&v["reveal"], shown);
            "the window is fullscreen" => v["reveal"]["top_active"] == true,
            "the window hides the island" => hidden
        )
    };
    hidden(d)?;
    let (area, width) = d.top(DESK, TOP);
    let base = d.grab(&area, "")?;
    let note = note("MiOS test fullscreen", "over a fullscreen window").timeout(1500);
    let film = d.film(&area, 1.5, note)?;
    let v = d.view(DESK);
    let (island, start) = (place(&v["island"]), blob(&first(&v)));
    let shown = v["island"]["shown"] == true && v["reveal"]["island_shown"] == true;
    let below = island[1] + island[3] + 2.0;
    let emerged = |(_, shot): &(f64, Picture)| {
        let ends = changed(&base, shot, [0.0, below, width, TOP]).1;
        ends.is_some_and(|ends| ends[3] > below + 30.0)
    };
    each!((island, start, &v["reveal"]);
        "the island comes back for the blob" => shown && d.has_island(DESK),
        "the blob starts at the island" => near(start[1], island[1], 2.0),
        "the blob is seen below the island" => film.iter().any(emerged)
    )?;
    d.gone(DESK, 6.0)?;
    let delay = setting(&["desktop", "topbar", "fullscreen_hide_delay_ms"]);
    pause(delay.as_integer().unwrap() as f64 / 1000.0 + 1.2);
    hidden(d)
}
fn needs_no_island(d: &mut Desk) -> Check {
    d.show("no-island")?;
    let (area, width) = d.top(DESK, TOP);
    let base = d.grab(&area, "")?;
    let (_, v) = d.card(DESK, note("MiOS test no island", "from the top centre"))?;
    let (from, card) = (place(&v["from"]), place(&v["to"]));
    let centred = |x: f64, off: f64| near(x, width / 2.0, off);
    each!((from, card, &v["fallback"]);
        "it knows that there is no island" => v["fallback"] == true,
        "it starts at the top centre" => centred(middle(from)[0], 1.0) && near(from[1], 8.0, 1.0),
        "the card is centred" => centred(middle(card)[0], 1.0)
    )?;
    let shot = d.grab(&area, "no-island")?;
    let seen = changed(&base, &shot, [0.0, 0.0, width, TOP]).1;
    let aside = changed(&base, &shot, [width - 420.0, 0.0, 420.0, TOP]).1;
    each!((seen, aside);
        "it is seen at the centre" => seen.is_some_and(|ends| centred((ends[0] + ends[2]) / 2.0, 12.0)),
        "nothing is seen at the top right" => aside.is_none()
    )
}
fn survives_malformed_ones(d: &mut Desk) -> Check {
    let huge = d.s.out.join("huge.ppm");
    let pixels = [200, 40, 40].repeat(8000 * 6000);
    fs::write(&huge, [&b"P6\n8000 6000\n255\n"[..], &pixels].concat())?;
    drop(pixels);
    let image = format!("{{'image-path': <'file://{}'>}}", huge.display());
    let bogus = "{'image-data': <(100, 100, 1, true, 8, 4, [byte 1, 2, 3])>}";
    let markup = "<b>b</b> <img src='file:///etc/passwd'/> <a href='x'>l</a>";
    let long = "B".repeat(20000);
    let all: [(&str, &str, &[&str], &str); 5] = [
        ("", "", &[], ""),
        ("MiOS test huge image", "", &[], &image),
        ("MiOS test bogus image-data", "x", &[], bogus),
        ("MiOS test <b>markup</b>", markup, &["a"], ""),
        ("MiOS test long", &long, &["", "", "x"], ""),
    ];
    for (title, body, actions, hints) in all {
        d.notify(note(title, body).actions(actions).hints(hints))?;
    }
    pause(1.5);
    let memory = |pid: &u32| {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let used = Regex::new(r"RssAnon:\s+(\d+) kB").unwrap();
        used.captures(&status)?[1].parse::<u64>().ok()
    };
    let kilobytes: u64 = shells(&d.s.runtime).iter().filter_map(memory).sum();
    let v = d.view(DESK);
    let card = |i: usize| all[i + 1].0;
    let picture = named(&v["cards"], "title", card(0));
    let body = named(&v["cards"], "title", card(2))["body"].clone();
    each!((titles(&v), kilobytes, &picture["height"], &body, &v["glass"]);
        "the shell still runs and keeps under 1 GB" => (1..1 << 20).contains(&kilobytes),
        "the newest four show" => titles(&v) == [0, 1, 2, 3].map(card),
        "the huge image is shown small" => picture["image"] == true && number(&picture["height"]) <= 240.0,
        "markup stays text" => body.as_str().is_some_and(|body| body.contains("<b>b</b>")),
        "the blob fits the output" => number(&v["glass"]["height"]) < extent(&d.s.output(DESK)).1
    )?;
    d.dismiss()?;
    fs::remove_file(huge)?;
    no_faults(d)
}
fn no_faults(d: &Desk) -> Check {
    let faults = faults(&d.s.log("shell"));
    ensure(faults.is_empty(), "the shell's log has no errors", &faults)
}
fn shows_the_shells_own(d: &mut Desk) -> Check {
    let title = "MiOS test shot toast";
    d.shell.ask(&d.s, &["shot", "toast", title, "Saved"]);
    let v = d.rest(DESK, 5.0, &[title])?;
    let (start, island) = (blob(&first(&v)), place(&v["island"]));
    each!((start, island); "it starts at the island" => near(start[1], island[1], 2.0))?;
    d.dismiss()?;
    no_faults(d)
}

type Step = (&'static str, fn(&mut Desk) -> Check);
#[rustfmt::skip]
const STEPS: [Step; 12] = [
    ("a notification grows out of the island and melts back", grows_out_of_the_island),
    ("a second one grows the same blob", stacks),
    ("cards close one by one", closes_one_by_one),
    ("actions run", runs_actions),
    ("critical ones stay", keeps_critical_ones),
    ("the blob is glass", is_glass),
    ("only the blob takes input", takes_input_only_in_the_blob),
    ("on a phone it grows from an island beside the middle", grows_on_a_phone),
    ("a fullscreen window shows the island for it", shows_over_a_fullscreen_window),
    ("without an island it comes from the top centre", needs_no_island),
    ("malformed ones do no harm", survives_malformed_ones),
    ("the shell's own use the same blob", shows_the_shells_own),
];
fn notifications() -> Check {
    let mut desk = Desk::open()?;
    let mut failed = Vec::new();
    for (name, step) in STEPS {
        if let Err(why) = desk.fresh().and_then(|()| step(&mut desk)) {
            failed.push(format!("{name}: {why}"));
        }
    }
    if let Err(why) = desk.s.close() {
        failed.push(format!("the session closes: {why}"));
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(failed.join("\n").into()),
    }
}

// Proofs that need no desktop.

/// A picture with this colour at each place.
fn drawn(width: usize, height: usize, colour: impl Fn(usize, usize) -> [u8; 3]) -> Picture {
    let spots = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let pixels = spots.flat_map(|(x, y)| colour(x, y)).collect::<Vec<u8>>();
    let head = format!("P6\n{width} {height}\n255\n");
    Picture::read(&[head.as_bytes(), &pixels].concat()).unwrap()
}
fn pictures() -> Check {
    let plain = drawn(40, 30, |_, _| [50; 3]);
    let box_of = |red: u8| {
        move |x, y| {
            let inside = (10..14).contains(&x) && (20..25).contains(&y);
            [if inside { red } else { 50 }, 50, 50]
        }
    };
    let (faint, clear) = (drawn(40, 30, box_of(74)), drawn(40, 30, box_of(75)));
    let whole = [0.0, 0.0, 40.0, 30.0];
    assert_eq!(changed(&plain, &faint, whole), (0.0, None));
    let ends = Some([10.0, 20.0, 14.0, 25.0]);
    assert_eq!(changed(&plain, &clear, whole), (20.0 / 1200.0, ends));
    let cut = Some([12.0, 22.0, 14.0, 25.0]);
    assert_eq!(
        changed(&plain, &clear, [12.0, 22.0, 4.0, 90.0]),
        (6.0 / 32.0, cut)
    );
    assert_eq!(changed(&plain, &clear, [0.0, 0.0, 10.0, 30.0]).1, None);

    // A checkered window, seen through frost and through nothing.
    let checks = drawn(200, 60, |x, y| [if (x + y) % 2 == 0 { 90 } else { 60 }; 3]);
    let frost = drawn(200, 60, |x, _| [70 + (x / 20) as u8; 3]);
    let card = [0.0, 0.0, 200.0, 60.0];
    let lit = drawn(200, 60, |_, y| [if y == 3 { 90 } else { 70 }; 3]);
    let look = |shot: &Picture, over: &Picture| {
        let [[behind, _], [left, spread]] = [&checks, shot].map(detail);
        [behind, left / behind, spread, edge_light(over, card, 20.0)]
    };
    let (glass, bare) = (look(&frost, &lit), look(&checks, &frost));
    glassy(glass)?;
    without_glass(bare)?;
    assert!(glassy(bare).is_err() && without_glass(glass).is_err());
    // At a limit it is no longer so.
    type Limits<'a> = (Look, fn(Look) -> Check, &'a [(usize, f64)]);
    let all: [Limits; 2] = [
        (glass, glassy, &[(0, 10.0), (1, 0.3), (2, 2.0), (3, 5.0)]),
        (bare, without_glass, &[(0, 10.0), (1, 0.5), (3, 3.0)]),
    ];
    for (good, judge, limits) in all {
        for (at, limit) in limits {
            let mut bad = good;
            bad[*at] = *limit;
            assert!(judge(bad).is_err(), "{bad:?}");
        }
    }
    assert_eq!(detail(&drawn(9, 9, |_, _| [7; 3])), [0.0, 0.0]);
    Ok(())
}
fn traces() -> Check {
    let step = |p: f64| json!({"p": p, "x": 1, "y": 2, "w": 3, "h": 4, "open": false});
    let event = |name: &str, p: f64| json!({"event": name, "p": p, "x": 5, "open": false});
    let of = |steps: &[f64]| {
        let old = [
            event("opening", 0.5),
            step(0.9),
            event("opening", 0.0),
            event("melting", 1.0),
        ];
        let moving = steps.iter().map(|p| step(*p)).collect();
        let all = [old.into(), moving, vec![event("idle", 0.0)]].concat();
        json!({ "trace": all })
    };
    let good = of(&[1.0, 0.4, 0.4, 0.0]);
    assert_eq!(first(&good)["p"], 0.0);
    let moments = melt(&good)?;
    assert_eq!((moments.len(), blob(moments[3])), (4, [1.0, 2.0, 3.0, 4.0]));
    for bad in [&[1.0, 0.4, 0.5, 0.0][..], &[1.0, 0.1], &[]] {
        assert!(melt(&of(bad)).is_err(), "{bad:?}");
    }
    assert!(melt(&Value::Null).is_err() && first(&Value::Null).is_null());
    assert!(
        !same(place(&Value::Null), [0.0; 4], 9.0),
        "no place is near nothing"
    );

    let log = "\x1b[33m WARN\x1b[0m quickshell.service.notifications: TypeError: bad image\n\
        WARN scene: QML AppMenu at @AppMenu.qml: Binding loop\n INFO fine\n";
    assert!(faults(log).is_empty());
    let bad = format!("{log} WARN scene: @Notifications.qml[3:4]: TypeError: x\n");
    assert_eq!(faults(&bad).len(), 1);
    Ok(())
}
/// The signals as the real monitor writes them, on a bus of this case's own.
fn hears_signals() -> Check {
    needs(&["dbus-run-session", "dbus-monitor", "gdbus"])?;
    let script = r#"dbus-monitor --session "$1" & sleep 0.5
send() { gdbus emit --session -o /org/freedesktop/Notifications -s "org.freedesktop.$@"; }
send Notifications.ActionInvoked 'uint32 7' "'edit'"
send Other.ActionInvoked 'uint32 8' "'edit'"
send Notifications.NotificationClosed 'uint32 7' 'uint32 3'
sleep 0.3; kill $!"#;
    let bus = run("dbus-run-session").args(["--", "sh", "-c", script, "sh", SIGNALS]);
    let told = bus.ok()?;
    let wanted = [("ActionInvoked", 7, "edit"), ("NotificationClosed", 7, "3")];
    assert_eq!(signals(&told), wanted, "{told}");
    Ok(())
}
fn stages() -> Check {
    let folder = tempfile::tempdir()?;
    stage_variants(folder.path())?;
    let read = |file: &str| fs::read_to_string(folder.path().join(file));
    lacks(&read("no-island/Config.qml")?, &["MiOS.PanelWindow {"])?;
    has(&read("no-island/Config.qml")?, &["MiOS.Notifications {"])?;
    lacks(
        &read("no-glass/NotifModel.qml")?,
        &["layerNamespace: \"mios-"],
    )?;
    let shipped = repo().join("usr/share/mios/quickshell");
    for (name, file, ..) in variants() {
        let both = [shipped.as_path(), &folder.path().join(name)];
        let told = run("diff").args(["-rq"]).args(both).done()?;
        // 1: they differ; 2: a file cannot be read.
        let one = told.code == 1 && told.out.lines().count() == 1;
        assert!(one && told.out.contains(file), "{}{}", told.out, told.err);
    }
    Ok(())
}

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("changed parts, frost and edge light are seen in pictures", pictures),
    ("a melt and the shell's faults are judged right", traces),
    ("a notification service's signals are heard", hears_signals),
    ("the shells without an island and without glass differ only there", stages),
    ("notifications are one glass blob that grows out of the status island", notifications),
];
