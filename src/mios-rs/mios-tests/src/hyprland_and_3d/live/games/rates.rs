// AI-hint: The live rows of the window frame rate: the pacing plugin's meter and the top bar's text against windows of known rate, in 2D and in the 3D room.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/games.rs, usr/share/mios/hyprland/plugins/mios-pacing/main.cpp, usr/share/mios/quickshell/Nested.qml, tools/native/mios-wl-fixtures/examples/mios-subsurface-churn.rs
//! `MIOS_PACING_SO` names a new pacing plugin, `MIOS_WL_CHURN` the built mios-subsurface-churn example.
use super::*;

fn agrees(got: f64, want: f64, share: f64, least: f64) -> bool {
    (got - want).abs() <= least.max(want * share)
}
/// The top bar's text: the output's rate, and the focused window's when it is shown.
fn island_right(state: &Value, window: Option<f64>) -> bool {
    let text = state["fps_text"].as_str().unwrap_or_default();
    let rate = |key: &str| state[key].as_f64().unwrap_or(-9.0);
    let (host, own) = (rate("fps"), rate("window_fps"));
    let output = if host >= 0.0 {
        format!("{host} FPS")
    } else {
        "FPS —".into()
    };
    match window {
        Some(want) => text == format!("{output}/{own} FPS") && agrees(own, want, 0.12, 2.0),
        None => !text.is_empty() && !text.contains('/') && own == -1.0,
    }
}
/// The video client's own last measured rate.
fn client_rate(log: &str) -> Option<f64> {
    log.rsplit("current: ").find_map(|last| {
        let end = last.find(|c: char| !c.is_ascii_digit() && c != '.');
        last[..end?].parse().ok()
    })
}

fn same(address: &Value, other: &str) -> bool {
    let number = |text: &str| u64::from_str_radix(text.trim_start_matches("0x"), 16).ok();
    let one = address.as_str().and_then(number);
    one.is_some() && one == number(other)
}

/// This checkout's top bar for a private session.
fn shell() -> String {
    let shell = repo().join("usr/share/mios/quickshell/Nested.qml");
    shell.canonicalize().unwrap().display().to_string()
}
fn rate_plan(plugin: &str, shown: bool) -> Plan {
    let (plugin, shell) = (format!("{plugin:?}"), format!("{:?}", shell()));
    Plan::default()
        .set("desktop.hyprland.mios-pacing", "path", &plugin)
        .set("desktop.nested", "shell_entry", &shell)
        .set("desktop.topbar", "window_fps", &shown.to_string())
}
/// A session with the frame rate plugin and the top bar.
struct Rates {
    session: Session,
    /// Whether the top bar shows the window's rate.
    shown: bool,
}
impl Rates {
    fn open(shown: bool) -> Fallible<Rates> {
        needs(&["quickshell"])?;
        let plugin = setting(&["desktop", "hyprland", "mios-pacing", "path"]);
        let plugin = plugin.as_str().unwrap().into();
        let plugin = std::env::var("MIOS_PACING_SO").unwrap_or(plugin);
        needs_path(&plugin)?;
        let session = rate_plan(&plugin, shown).open()?;
        let rates = Rates { session, shown };
        rates.island(|state| state["fps"].as_f64() >= Some(0.0))?;
        // A change of size while a video window opens can stop it.
        settle(&rates.session)?;
        Ok(rates)
    }
    fn status(&self) -> Value {
        let told = self.session.ctl(&["mios-pacing", "status"]);
        serde_json::from_str(&told).unwrap_or_default()
    }
    /// What the top bar says, once it says this.
    fn island(&self, wanted: impl Fn(&Value) -> bool) -> Fallible<Value> {
        let mut last = Value::Null;
        let state = wait(8.0, || {
            let ask = self.session.run("quickshell").args(["ipc", "--path"]);
            let ask = ask.args([&shell(), "--any-display", "call", "topbar", "state"]);
            last = serde_json::from_str(&ask.done().ok()?.out).unwrap_or_default();
            wanted(&last).then(|| last.clone())
        });
        Ok(state.ok_or(format!("the top bar says {last}"))?)
    }
    fn focus(&self, address: &str) -> Check {
        let focused = || same(&self.session.json("activewindow")["address"], address);
        for _ in 0..3 {
            let call = format!("focus({{window='address:{address}'}})");
            self.session.dispatch(&call)?;
            if wait(3.0, || focused().then_some(())).is_some() {
                return Ok(());
            }
        }
        Err(format!("{address} did not get the focus").into())
    }
    /// The status after the meter followed this window for a while without a break.
    fn held(&self, address: &str, seconds: f64) -> Fallible<Value> {
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            let before = &self.status()["window"];
            if !same(&before["address"], address) {
                self.focus(address).ok();
                pause(0.3);
                continue;
            }
            pause(seconds);
            let status = self.status();
            let now = &status["window"];
            if same(&now["address"], address) && now["follows"] == before["follows"] {
                return Ok(status);
            }
        }
        Err(format!("the meter lost {address}: {}", self.status()).into())
    }
    /// The meter and the top bar must show this rate; None: the output's own, for a client that draws every frame.
    fn measure(&self, what: &str, address: &str, rate: Option<f64>) -> Check {
        self.focus(address)?;
        pause(1.0);
        let mut status = self.held(address, 1.6)?;
        let share = if matches!(rate, Some(r) if r != 20.0) {
            0.08
        } else {
            0.1
        };
        // The output's rate swings with the desktop around it.
        let tries = if rate.is_some() { 1 } else { 4 };
        for left in (0..tries).rev() {
            let output = status["outputs"][0]["rendered_fps"].as_f64();
            let own = status["window"]["fps"].as_f64().unwrap_or(-1.0);
            let want = rate.or(output).unwrap_or(0.0);
            let above = rate.is_none() && own > want * 1.1 + 1.5;
            right(
                !above,
                "more frames than the output shows",
                (what, own, want),
            )?;
            if want > 0.0 && agrees(own, want, share, 1.5) {
                break;
            }
            right(left > 0, "the wrong rate", (what, own, want))?;
            pause(0.5);
            status = self.held(address, 0.6)?;
        }
        let output = &status["window"]["output"];
        right(*output == self.session.monitor()["name"], what, output)?;
        let state = self.island(|state| {
            let window = state["window_fps"].as_f64() >= Some(0.0);
            let text = state["fps_text"].as_str().unwrap_or_default();
            window == self.shown && !text.is_empty()
        })?;
        let want = rate.or(state["fps"].as_f64()).filter(|_| self.shown);
        right(island_right(&state, want), what, (state, want))
    }
    /// A video window of this rate, measured and checked against what it says itself.
    fn video(&mut self, rate: u32) -> Check {
        let what = format!("video-{rate}");
        let mut video = self.session.command("sh");
        let pipe = "exec gst-launch-1.0 -v videotestsrc is-live=true pattern=ball num-buffers=$(($0 * 120)) ! \
            video/x-raw,framerate=$0/1,width=320,height=240 ! \
            fpsdisplaysink video-sink=waylandsink text-overlay=false sync=true";
        video.args(["-c", pipe, &rate.to_string()]);
        let (pid, address) = client(&mut self.session, &what, &mut video)?;
        self.measure(&what, &address, Some(rate.into()))?;
        let own = client_rate(&self.session.log(&what)).unwrap_or(-9.0);
        let meter = self.status()["window"]["fps"].as_f64().unwrap_or(-1.0);
        right(agrees(meter, own, 0.08, 1.5), &what, (meter, own))?;
        self.session.stop(pid);
        Ok(())
    }
    fn terminal(&mut self, name: &str, script: &str) -> Fallible<(u32, String)> {
        let mut terminal = self.session.command("alacritty");
        terminal.args(["-o", "cursor.style.blinking=\"Never\"", "--class", name]);
        terminal.args(["-e", "bash", "-c", script]);
        client(&mut self.session, name, &mut terminal)
    }
}
/// Rewrites one line 20 times a second for two minutes, without drift.
const PRINTER: &str = r"LC_ALL=C; t=${EPOCHREALTIME/./}
for ((i = 0; i < ${1:-2400}; i++)); do
printf '\r%06d' $i; ((t += 50000, left = t - ${EPOCHREALTIME/./}))
((left > 0)) && { printf -v s 0.%06d $left; read -rt $s; }
done; :";

pub fn judged_right() -> Check {
    assert!(agrees(24.0, 25.5, 0.08, 1.5) && !agrees(24.0, 60.0, 0.08, 1.5));
    assert!(agrees(56.0, 60.0, 0.1, 1.5) && !agrees(53.0, 60.0, 0.1, 1.5));
    for (fps, own, text, want, good) in [
        (60, 24, "60 FPS/24 FPS", Some(24.0), true),
        (-1, 24, "FPS —/24 FPS", Some(24.0), true),
        (60, -1, "60 FPS", None, true),
        (60, 60, "60 FPS/60 FPS", Some(24.0), false),
        (60, 24, "60 FPS/60 FPS", Some(24.0), false),
        (60, 24, "60 FPS", Some(24.0), false),
        (60, 24, "60 FPS/24 FPS", None, false),
        (60, -1, "60 FPS/-1 FPS", None, false),
        (60, -1, "", None, false),
    ] {
        let state = json!({"fps": fps, "window_fps": own, "fps_text": text});
        assert_eq!(island_right(&state, want), good, "{state}");
    }
    let log =
        "dropped: 0, current: 1.5, average: 2\ndropped: 0, current: 23.98, average: 24\ncurrent: 2";
    assert_eq!(client_rate(log), Some(23.98));
    assert_eq!(client_rate("no rate"), None);
    assert!(same(&json!("0x00aF"), "0xaf") && !same(&Value::Null, "0xaf"));
    let plan: toml::Table = rate_plan("/a.so", false).settings.parse()?;
    let desktop = &plan["desktop"];
    let plugin = &desktop["hyprland"]["mios-pacing"]["path"];
    assert_eq!(plugin.as_str(), Some("/a.so"));
    assert_eq!(desktop["topbar"]["window_fps"].as_bool(), Some(false));
    assert_eq!(desktop["nested"]["shell_entry"].as_str(), Some(&*shell()));
    // 20 lines take a second, however long each takes to print.
    let from = Instant::now();
    let printer = "sleep 3 | bash -c \"$0\" - 20";
    let lines = run("sh").args(["-c", printer, PRINTER]).ok()?;
    assert_eq!(lines.matches('\r').count(), 20);
    assert!(from.elapsed() >= Duration::from_secs(1));
    Ok(())
}
pub fn shown() -> Check {
    needs(&["gst-launch-1.0", "alacritty", "bash", "vkcube"])?;
    let room = setting(&["desktop", "hyprland", "hypr3d", "path"]);
    needs_path(room.as_str().unwrap())?;
    let mut rates = Rates::open(true)?;
    rates.video(24)?;
    rates.video(15)?;
    let (paced, address) = rates.terminal("paced", PRINTER)?;
    let mut cube = rates.session.command("vkcube");
    cube.args(["--wsi", "wayland", "--c", "12000"]);
    let (cube, cube_address) = client(&mut rates.session, "vkcube", &mut cube)?;
    rates.measure("a terminal", &address, Some(20.0))?;
    rates.measure("vkcube", &cube_address, None)?;
    rates.session.stop(paced);
    // The room focuses the window it looks at. A video's subsurface stops in it, so none is measured there.
    rates.session.toggle_room()?;
    pause(1.0);
    rates.measure("vkcube in the room", &cube_address, None)?;
    rates.session.stop(cube);
    let (paced, address) = rates.terminal("paced-in-room", PRINTER)?;
    rates.measure("a terminal in the room", &address, Some(20.0))?;
    rates.session.toggle_room()?;
    pause(2.0);
    rates.session.stop(paced);
    let (_, address) = rates.terminal("idle", "exec sleep 120")?;
    rates.focus(&address)?;
    pause(3.0);
    let window = &rates.status()["window"];
    let none = window["fps"].as_f64().is_some_and(|fps| fps < 1.0);
    right(none && same(&window["address"], &address), "idle", window)?;
    let state = rates.island(|state| state["window_fps"] == 0)?;
    let text = state["fps_text"].as_str().unwrap_or_default();
    right(text.ends_with("/0 FPS"), "idle", text)?;
    rates.session.dispatch("focus({workspace=9})")?;
    pause(1.5);
    let status = rates.status();
    let none = status.get("window") == Some(&Value::Null);
    right(none, "nothing has the focus", status)?;
    let state = rates.island(|state| state["window_fps"] == -1)?;
    right(island_right(&state, None), "nothing has the focus", state)?;
    rates.session.close()
}
pub fn hidden() -> Check {
    needs(&["gst-launch-1.0"])?;
    let mut rates = Rates::open(false)?;
    rates.video(24)?;
    rates.session.close()
}
pub fn forgotten() -> Check {
    // Built in tools/native: cargo build --release -p mios-wl-fixtures --example mios-subsurface-churn
    let built = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from);
    let built = built.unwrap_or_else(|| repo().join("tools/native/target"));
    let built = built.join("x86_64-unknown-linux-musl/release/examples");
    let churn = std::env::var_os("MIOS_WL_CHURN").map(PathBuf::from);
    let churn = churn.unwrap_or_else(|| built.join("mios-subsurface-churn"));
    needs_path(&churn)?;
    let mut rates = Rates::open(true)?;
    // 30 frames a second, a new subsurface every 3 frames, for 20 seconds.
    let mut command = rates.session.command(churn);
    command.args(["30", "3", "20"]);
    let (_, address) = client(&mut rates.session, "churn", &mut command)?;
    rates.measure("subsurface churn", &address, Some(30.0))?;
    let mut watched = Vec::new();
    for _ in 0..12 {
        let window = &rates.status()["window"];
        let ours = same(&window["address"], &address);
        watched.extend(window["watched"].as_u64().filter(|_| ours));
        pause(0.5);
    }
    let few = watched.iter().max().is_some_and(|most| *most <= 3);
    right(few, "it watches closed surfaces", watched)?;
    let closed = || {
        let log = rates.session.log("churn");
        log.rsplit_once("destroyed=")?.1.trim().parse::<u32>().ok()
    };
    let closed = wait(30.0, closed);
    right(closed >= Some(100), "too few surfaces were closed", closed)?;
    rates.session.close()
}
