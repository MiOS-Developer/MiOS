// AI-hint: Live tests of ShaderGlass and glass plugins on screen, and of the MiOS patches against their upstream sources.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, src/mios-rs/miosd/src/shaderglass.rs, usr/share/mios/shaderglass/patches/winecap-mios-portal.patch, usr/share/mios/hyprland/patches, tests/fixtures/capture-windows.qml, tests/fixtures/surface_decorations.cpp
//! `MIOS_SHADERGLASS_INSTALL_DIR`, `MIOS_HYPRGLASS_SO` and `MIOS_HYPRBARS_SO` test a build that is not installed.
//! `MIOS_SHADERGLASS_SRC`, `MIOS_HYPRGLASS_SRC` and `MIOS_HYPRLAND_SOURCE` name checkouts; `MIOS_TEST_ONLINE=1` clones the first two.
use super::*;
use regex::Regex;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{fs::symlink, net::UnixStream},
};

/// The class of the window under test.
const TARGET: &str = "mios-glass-target";
const WINECAP: &str = "usr/share/mios/shaderglass/patches/winecap-mios-portal.patch";

/// A text of mios.toml below [desktop], by its dotted path.
fn word(path: &str) -> &'static str {
    let path: Vec<_> = ["desktop"].into_iter().chain(path.split('.')).collect();
    setting(&path).as_str().unwrap()
}
/// A file the caller names, or the installed one.
fn build(name: &str, installed: &str) -> Fallible<String> {
    let path = std::env::var(name).unwrap_or_else(|_| installed.into());
    needs_path(&path)?;
    Ok(path)
}
fn plugin(name: &str) -> Fallible<String> {
    let installed = word(&format!("hyprland.{name}.path"));
    build(&format!("MIOS_{}_SO", name.to_uppercase()), installed)
}
/// The text of a plugin that must have these names in it.
fn own_build(name: &str, names: &str) -> Fallible<String> {
    let code = fs::read(plugin(name)?)?;
    let code = String::from_utf8_lossy(&code).into_owned();
    has(&code, &names.split(' ').collect::<Vec<_>>())?;
    Ok(code)
}
/// Whether a program still runs; one that ended and was not collected does not.
fn running(pid: u32) -> bool {
    let state = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    !state.is_empty() && !state.contains(") Z")
}

/// The shader in a pane's title, once it captures.
fn shader_in(title: &str) -> Option<String> {
    let inside = title.strip_prefix("ShaderGlass (")?.strip_suffix(')')?;
    let first = inside.split(',').next()?.trim();
    (!first.is_empty() && first != "no input selected").then(|| first.into())
}
/// The windows a session left attached, in the shared state file.
fn attached(store: &Value, runtime: &Path) -> Vec<Value> {
    let sessions = store["sessions"].as_object().into_iter().flatten();
    let own = sessions.filter(|(_, one)| one["runtime"] == *runtime.to_string_lossy());
    let panes = own.flat_map(|(_, one)| one["attached"].as_array().into_iter().flatten());
    panes.map(|pane| pane["address"].clone()).collect()
}
/// Whether red, blue, green and yellow each have 50 pixels, also when a shader darkens them.
fn all_corners(picture: &Picture) -> bool {
    let mut seen = [0; 4];
    for [r, g, b] in picture.pixels().map(|p| p.map(i32::from)) {
        seen[0] += i32::from(r > 50 && r > 3 * g && r > 3 * b);
        seen[1] += i32::from(b > 70 && b > 2 * r && g > 2 * r && b > g);
        seen[2] += i32::from(g > 50 && g > 3 * r && g > 3 * b);
        let even = 2 * r > g && r < 2 * g;
        seen[3] += i32::from(r > 70 && g > 70 && 2 * b < r.min(g) && even);
    }
    seen.iter().all(|pixels| *pixels >= 50)
}
/// Whether the middle of a window has its own colour (0 red, 1 green) and not the other's.
fn own_colour(window: &Picture, colour: usize) -> bool {
    let (w, h) = (window.width, window.height);
    let mean = window.part(w / 4, h / 4, w / 2, h / 2).mean();
    mean[colour] > (3.0 * mean[1 - colour]).max(30.0)
}
/// The largest change of a colour channel at a window's top and left edge, and in its middle.
fn change(off: &Picture, on: &Picture) -> [u8; 2] {
    let most = |spots: &str, deep: usize| {
        let spots = spots.split(' ').map(|spot| {
            let (x, y) = spot.split_once(',').unwrap();
            let at =
                |share: &str, all: usize| deep.max(all * share.parse::<usize>().unwrap() / 100);
            (at(x, off.width), at(y, off.height))
        });
        let pairs = spots.flat_map(|(x, y)| off.at(x, y).into_iter().zip(on.at(x, y)));
        pairs.map(|(a, b)| a.abs_diff(b)).max().unwrap()
    };
    let edge = [2, 3, 4].map(|deep| most("30,0 45,0 60,0 75,0 0,40 0,55 0,70", deep));
    let middle = most("35,45 50,45 65,45 35,60 50,60 65,60", 0);
    [edge.into_iter().max().unwrap(), middle]
}
/// Lit at the edge, with the content left alone.
fn lit([edge, middle]: [u8; 2]) -> bool {
    edge >= 4 && middle < 3
}

/// What Hyprland's configuration check complains about. It loads no plugins, so it does not know their settings.
fn config_errors(told: &str) -> Fallible<Vec<&str>> {
    let result = told.split_once("Config parsing result");
    let (_, lines) = result.ok_or(format!("no result: {told}"))?;
    let fine = Regex::new(r"^\s*$|config ok|unknown config key 'plugin\.")?;
    Ok(lines
        .lines()
        .skip(1)
        .filter(|line| !fine.is_match(line))
        .collect())
}
/// The menu commands the WineCap patch sends that ShaderGlass numbers otherwise.
fn wrong_commands(patch: &str, header: &str) -> Vec<String> {
    let sent = Regex::new(r"#define MIOS_(ID[A-Z_]*) (\d+)").unwrap();
    let sent: Vec<_> = sent.captures_iter(patch).collect();
    assert_eq!(sent.len(), 3, "the patch sends three commands");
    let wrong = sent.iter().filter(|one| {
        let real = format!(r"(?m)^\s*#define {}\s+{}\s*$", &one[1], &one[2]);
        !Regex::new(&real).unwrap().is_match(header)
    });
    wrong.map(|one| one[1].into()).collect()
}
/// What makes hyprglass take `live_resample_fps = 0` as no limit: a file and what it must have, for windows and layers.
const NO_LIMIT: &str = r#"PluginConfig.hpp WINDOWS_LIVE_RESAMPLE_FPS\s*=\s*"plugin:hyprglass:windows:live_resample_fps"
PluginConfig.hpp LAYERS_LIVE_RESAMPLE_FPS\s*=\s*"plugin:hyprglass:layers:live_resample_fps"
PluginConfig.cpp addConfigValue<Config::Values::Int>\(handle, ConfigKeys::WINDOWS_LIVE_RESAMPLE_FPS,
PluginConfig.cpp addConfigValue<Config::Values::Int>\(handle, ConfigKeys::LAYERS_LIVE_RESAMPLE_FPS,
PluginConfig.cpp "plugin:hyprglass:" \+ dotted
PluginConfig.cpp std::replace\(optionPath\.begin\(\), optionPath\.end\(\), '\.', ':'\)
GlassDecoration.cpp windowsLiveResampleFps
GlassDecoration.cpp \bfps\s*>\s*0\b
GlassLayerSurface.cpp layersLiveResampleFps
GlassLayerSurface.cpp \bfps\s*>\s*0\b"#;
fn limits(source: impl Fn(&str) -> Fallible<String>) -> Fallible<Vec<&'static str>> {
    let mut missing = Vec::new();
    for line in NO_LIMIT.lines() {
        let (file, wanted) = line.split_once(' ').unwrap();
        if !Regex::new(wanted)?.is_match(&source(file)?) {
            missing.push(line);
        }
    }
    Ok(missing)
}
/// The optical shader in a built hyprglass must not cut the shoulders of the controls tab.
fn whole_controls(plugin: &str) -> Check {
    let shader = |text: &&str| text.contains("void main()") && text.contains("float tabLight");
    let shaders: Vec<&str> = plugin.split('\0').filter(shader).collect();
    let [shader] = shaders[..] else {
        return Err(format!("{} optical shaders", shaders.len()).into());
    };
    has(shader, &["if (shapeMode == 0 && hasMask)"])?;
    has(shader, &["if (shapeMode == 0 && cornerSdf > 0.0) discard;"])
}

/// git in a checkout, with the caller's way to the network.
fn git(at: &Path, args: &[&str]) -> Run {
    let mut git = run("git").dir(at).args(args).limit(300);
    for name in ["HTTPS_PROXY", "SSL_CERT_FILE", "GIT_SSL_CAINFO"] {
        if let Some(value) = std::env::var_os(name) {
            git = git.env(name, value);
        }
    }
    git
}
/// The checkout the caller names, or a new clone; the folder is for scratch files.
fn checkout(name: &str, url: &str) -> Fallible<(PathBuf, tempfile::TempDir)> {
    let dir = tempfile::tempdir()?;
    if let Some(given) = std::env::var_os(name) {
        return Ok((fs::canonicalize(given)?, dir));
    }
    if std::env::var("MIOS_TEST_ONLINE").as_deref() != Ok("1") {
        skip(format!("needs a checkout in {name}, or MIOS_TEST_ONLINE=1"))?;
    }
    let clone = git(dir.path(), &["clone", "-q", "-n", "--filter=blob:none"]);
    if let Err(why) = clone.args([url, "src"]).ok() {
        skip(format!("needs {url}: {why}"))?;
    }
    Ok((dir.path().join("src"), dir))
}

/// The programs of a Wine prefix.
fn wine(prefix: &Path) -> Vec<u32> {
    let find = "grep -lsxzF \"WINEPREFIX=$0\" /proc/[0-9]*/environ";
    let found = run("sh").args(["-c", find]).args([prefix]).done();
    let found = found.map_or_else(|_| String::new(), |done| done.out);
    let pids = found.lines().filter_map(|path| path.split('/').nth(2));
    pids.filter_map(|pid| pid.parse().ok()).collect()
}
/// Private folders for Wine, the portal and the store. Wine outlives what started it, so it is ended by its prefix.
struct Home(tempfile::TempDir);
impl Home {
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn wine(&self) -> Vec<u32> {
        wine(&self.at("XDG_DATA_HOME/mios/shaderglass/prefix"))
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        wait(30.0, || self.wine().is_empty().then_some(()));
        self.wine().iter().for_each(|pid| signal(*pid, "KILL"));
    }
}

const PORTAL: &str = "xdg-permission-store org.freedesktop.impl.portal.PermissionStore
xdg-desktop-portal-hyprland org.freedesktop.impl.portal.desktop.hyprland
xdg-desktop-portal org.freedesktop.portal.Desktop";
const BUS: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><keep_umask/><listen>ADDRESS</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"#;

/// The real ShaderGlass in a private session with its own D-Bus, portal and Wine prefix.
struct Glass {
    session: Session,
    home: Home,
    miosd: String,
    /// The window under test.
    target: String,
    supervisor: u32,
}
impl Glass {
    fn open() -> Fallible<Glass> {
        Host::here()?;
        needs(&["alacritty", "grim", "dbus-daemon", "busctl"])?;
        let miosd = build("MIOS_MIOSD_BIN", "/usr/bin/miosd")?;
        let install = word("shaderglass.install_dir");
        let install = build("MIOS_SHADERGLASS_INSTALL_DIR", install)?;
        needs_path(format!("{install}/ShaderGlass.exe"))?;
        needs_path(format!("{install}/WineCap.dll"))?;
        needs_path(word("shaderglass.wine.binary"))?;
        let portal = || PORTAL.lines().filter_map(|line| line.split_once(' '));
        for (program, _) in portal() {
            needs_path(format!("/usr/libexec/{program}"))?;
        }
        let home = tempfile::Builder::new().prefix("mios-glass-").tempdir()?;
        let home = Home(home);
        let at = |name: &str| home.at(name).display().to_string();
        let own = "desktop.shaderglass";
        // Wine's X11 driver could reach the person's own XWayland through its abstract socket.
        let mut session = Plan::default()
            .args(&["--layout", "window"])
            .set("desktop.nested", "width", "1920")
            .set("desktop.nested", "height", "1080")
            .set(own, "install_dir", &format!("{install:?}"))
            .set(own, "update_dir", &format!("{:?}", at("none")))
            .set("desktop.shaderglass.wine", "driver", "\"wayland\"")
            .open()?;
        let sound = session.parent.env["XDG_RUNTIME_DIR"].clone();
        let mut env = |name: &str, value: String| session.host.env.insert(name.into(), value);
        for name in ["DATA", "STATE", "CONFIG", "CACHE"].map(|one| format!("XDG_{one}_HOME")) {
            fs::create_dir(home.at(&name))?;
            env(&name, at(&name));
        }
        write(&home.at("user.toml"), "");
        env("MIOS_USER_TOML", at("user.toml"));
        env("MIOS_USER_TOML_D", at("none"));
        env("MIOS_HOST_TOML", at("none"));
        env("PIPEWIRE_RUNTIME_DIR", sound);
        env("XDG_CURRENT_DESKTOP", "Hyprland".into());
        let bus = format!("unix:path={}", at("bus"));
        env("DBUS_SESSION_BUS_ADDRESS", bus.clone());
        write(&home.at("bus.conf"), &BUS.replace("ADDRESS", &bus));
        let picker = format!("#!/bin/sh\nexec '{miosd}' shaderglass pick \"$@\"\n");
        stand_in(&home.at(""), "picker", &picker);
        let picker = format!("custom_picker_binary = {}", at("picker"));
        let picker = format!("screencopy {{\nallow_token_by_default = true\n{picker}\n}}\n");
        write(&home.at("XDG_CONFIG_HOME/hypr/xdph.conf"), &picker);

        let mut daemon = session.command("dbus-daemon");
        daemon.args(["--nofork", "--config-file", &at("bus.conf")]);
        session.start("bus", &mut daemon)?;
        wait(5.0, || home.at("bus").exists().then_some(())).ok_or("no private bus")?;
        for (program, name) in portal() {
            let mut command = session.command(format!("/usr/libexec/{program}"));
            session.start(program, &mut command)?;
            let asked = || session.run("busctl").args(["--user", "status", name]).ok();
            wait(20.0, || asked().ok()).ok_or(format!("{program} did not start"))?;
        }
        let ask = "--user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.ScreenCast AvailableSourceTypes";
        let sources = || session.run("busctl").args(ask.split(' ')).ok().ok();
        let some = || sources().filter(|told| !told.trim().ends_with(" 0"));
        wait(20.0, some).ok_or("the private portal offers no screen cast")?;
        let prefix = session.run(&miosd).args(["shaderglass", "prefix"]);
        prefix.limit(400).ok()?;
        let (target, supervisor) = (String::new(), 0);
        Ok(Glass {
            session,
            home,
            miosd,
            target,
            supervisor,
        })
    }
    /// Starts the supervisor, with other settings than the session's if given.
    fn supervise(&mut self, name: &str, settings: Option<&Path>) -> Check {
        let mut serve = self.session.command(&self.miosd);
        serve.args(["shaderglass", "serve"]);
        if let Some(settings) = settings {
            serve.env("MIOS_VENDOR_TOML", settings);
        }
        self.supervisor = self.session.start(name, &mut serve)?;
        let up = self.until(20.0, "an answer", || self.ask("ping")["ok"] == true);
        up.map_err(|e| format!("{e}\n{}", self.session.log(name)).into())
    }
    /// Stops the supervisor as a person would, and waits for it and for Wine.
    fn quit(&mut self) -> Check {
        self.ask("stop");
        self.until(30.0, "the supervisor's end", || !running(self.supervisor))?;
        self.session.stop(self.supervisor);
        self.until(30.0, "Wine's end", || self.home.wine().is_empty())
    }
    /// The supervisor's answer to a command for the target; null if there is none.
    fn ask(&self, command: &str) -> Value {
        let ask = || -> Fallible<Value> {
            let socket = self.session.runtime.join("mios/shaderglass/control.sock");
            let mut socket = UnixStream::connect(socket)?;
            socket.set_read_timeout(Some(Duration::from_secs(30)))?;
            let ask = json!({"cmd": command, "target": self.target, "setup": false});
            writeln!(socket, "{ask}")?;
            let mut told = String::new();
            BufReader::new(socket).read_line(&mut told)?;
            Ok(serde_json::from_str(&told)?)
        };
        ask().unwrap_or_default()
    }
    /// `miosd shaderglass COMMAND --window TARGET`.
    fn command(&self, command: &str) -> Fallible<Value> {
        let run = self.session.run(&self.miosd);
        let run = run.args(["shaderglass", command, "--window", &self.target]);
        Ok(serde_json::from_str(&run.ok()?)?)
    }
    /// What the supervisor says about the target's pane: "pid", "window", "state"...; null without a pane.
    fn pane(&self, key: &str) -> Value {
        let status = self.ask("status");
        let mut panes = status["panes"].as_array().into_iter().flatten();
        let own = panes.find(|pane| pane["target"] == *self.target);
        own.map(|pane| pane[key].clone()).unwrap_or_default()
    }
    /// The pane's window.
    fn window(&self) -> Option<Value> {
        self.session.window(self.pane("window").as_str()?)
    }
    /// The shader the pane shows.
    fn shader(&self) -> Option<String> {
        shader_in(self.window()?["title"].as_str()?)
    }
    /// Waits for this, or fails with all there is to know.
    fn until(&self, seconds: f64, what: &str, holds: impl Fn() -> bool) -> Check {
        if wait(seconds, || holds().then_some(())).is_some() {
            return Ok(());
        }
        let windows = (self.session.window(&self.target), self.window());
        let (told, saved) = (self.ask("status"), self.store());
        Err(format!("not seen: {what}\n{told}\n{windows:?}\n{saved}").into())
    }
    /// Waits for a pane that shows another shader than this one.
    fn shader_after(&self, old: &str, seconds: f64) -> Fallible<String> {
        let new = || self.shader().is_some_and(|name| name != old);
        self.until(seconds, &format!("a shader after {old:?}"), new)?;
        Ok(self.shader().unwrap_or_default())
    }
    /// The pane is the same program, shows this shader and lies exactly over its window.
    fn keeps(&self, when: &str, seconds: f64, pid: &Value, shader: &str) -> Check {
        self.until(0.0, when, || {
            self.pane("pid") == *pid && self.shader().as_deref() == Some(shader)
        })?;
        let place = |name: &str| self.session.place(name);
        let own = || self.pane("window").as_str().and_then(place);
        let over = || own().is_some() && own() == place(&self.target);
        self.until(seconds, &format!("the pane over its window {when}"), over)
    }
    fn attach(&self) -> Fallible<String> {
        self.ask("attach");
        self.shader_after("", 90.0)
    }
    fn detach(&self) -> Check {
        self.ask("detach");
        self.until(30.0, "no pane", || self.pane("pid").is_null())
    }
    fn change(&self, calls: &str) -> Check {
        change_window(&self.session, &self.target, calls)
    }
    /// Opens a floating terminal there and makes it the target.
    fn aim(&mut self, class: &str, script: &str, place: [i32; 4]) -> Check {
        self.target = show(&mut self.session, class, "MiOS test", script)?;
        self.change("float({action='enable',W})")?;
        self.change(&at(place))?;
        pause(1.0);
        Ok(())
    }
    /// Picks the next shader as a person does: setup on, ShaderGlass' own key, setup off. Gives both answers.
    fn pick(&self) -> Fallible<[Value; 2]> {
        let old = self.shader().unwrap_or_default();
        let pane = self.pane("window");
        let window = format!("window='address:{}'", pane.as_str().ok_or("no pane")?);
        let on = self.ask("setup");
        pause(1.5);
        let picked = (0..3).find_map(|_| {
            for state in ["down", "up"] {
                let key = format!("send_key_state({{mods='',key='n',state='{state}',{window}}})");
                self.session.dispatch(&key).ok();
                pause(0.05);
            }
            self.shader_after(&old, 5.0).ok()
        });
        let off = self.ask("setup");
        picked.ok_or(format!("no shader was picked after {old}: {on} {off}"))?;
        Ok([on, off])
    }
    fn store_file(&self) -> PathBuf {
        let folder = word("shaderglass.state.directory");
        self.home.at(&format!("XDG_STATE_HOME/{folder}/state.json"))
    }
    fn store(&self) -> Value {
        let file = fs::read(self.store_file()).unwrap_or_default();
        serde_json::from_slice(&file).unwrap_or_default()
    }
    /// The target's class remembers this shader, and ShaderGlass' own default profile is as it was.
    fn saved(&self, shader: &str, default: &str) -> Check {
        let path = self.store()["classes"][TARGET]["shader"].clone();
        let path = path.as_str().unwrap_or_default();
        let same = || path.rsplit('/').next() == Some(shader);
        self.until(0.0, &format!("{shader} saved"), same)?;
        assert_eq!(self.profile()?, default, "the default profile changed");
        Ok(())
    }
    /// The check sum of ShaderGlass' own default profile.
    fn profile(&self) -> Fallible<String> {
        let users = "\"$XDG_DATA_HOME\"/mios/shaderglass/prefix/drive_c/users";
        let file = format!("{users}/*/AppData/Local/ShaderGlassDefault.sgp");
        let sum = self.session.run("sh");
        sum.args(["-c", &format!("sha256sum {file}")]).ok()
    }
    /// A picture of where the target is.
    fn picture(&self, name: &str) -> Fallible<Picture> {
        crop(&self.session, &self.session.picture(name)?, &self.target)
    }
    /// No capture request is left for another picker.
    fn no_requests(&self) -> Check {
        let list = "ls \"$XDG_RUNTIME_DIR\"/mios/shaderglass/picks/*.json";
        let left = self.session.run("sh").args(["-c", list]).done()?;
        assert_eq!(left.out, "", "requests are left");
        Ok(())
    }
}
/// Window calls such as "pin({W,action='enable'}); close({W})", where W is the window.
fn change_window(session: &Session, window: &str, calls: &str) -> Check {
    for call in calls.split("; ") {
        let call = call.replace('W', &format!("window='address:{window}'"));
        session.dispatch(&format!("window.{call}"))?;
    }
    Ok(())
}
fn at([x, y, width, height]: [i32; 4]) -> String {
    format!("resize({{x={width},y={height},W}}); move({{x={x},y={y},W}})")
}
/// Opens an opaque terminal whatever the person's own terminal settings are; gives its address.
fn show(session: &mut Session, class: &str, title: &str, script: &str) -> Fallible<String> {
    let mut terminal = session.command("alacritty");
    terminal.args(["--class", class, "--title", title]);
    terminal.args(["-o", "window.opacity=1.0", "-e", "sh", "-c", script]);
    session.opened(class, &mut terminal)
}
/// The part of a picture of the output that a window covers.
fn crop(session: &Session, all: &Picture, window: &str) -> Fallible<Picture> {
    let scale = session.monitor()["scale"].as_f64().ok_or("no scale")?;
    let place = session.place(window).ok_or("the window is gone")?;
    let [x, y, width, height] = place.map(|n| (n * scale) as usize);
    Ok(all.part(x, y, width, height))
}
/// A terminal script that draws when its size changes.
fn drawn(draw: &str) -> String {
    format!("while :; do n=$(stty size); if [ \"$n\" != \"$o\" ]; then o=$n\n{draw}\nfi; sleep 0.2; done")
}
fn filled(rgb: &str) -> String {
    drawn(&format!(r"printf '\033[48;2;{rgb}m\033[2J\033[H'"))
}
const CORNERS: &str = r#"at() { for d in 0 1 2; do printf '\033[%d;%dH\033[48;2;%sm          \033[0m' $(($1 + d)) $2 "$3"; done; }
low=$((${n% *} - 5)); right=$((${n#* } - 12)); printf '\033[0m\033[2J'
at 3 3 '255;25;25'; at 3 $right '15;120;255'; at $low 3 '25;255;25'; at $low $right '255;255;25'"#;

/// A made-up picture of 100 by 100.
fn made(paint: impl Fn(usize, usize) -> [u8; 3]) -> Picture {
    let mut bytes = b"P6\n100 100\n255\n".to_vec();
    bytes.extend((0..10000).flat_map(|n| paint(n % 100, n / 100)));
    Picture::read(&bytes).unwrap()
}

/// Name | window calls that enter the state | calls that leave it.
const STATES: &str = "maximized | fullscreen({W,mode='maximized',action='set'}) | fullscreen({W,mode='maximized',action='unset'})
fullscreen | fullscreen({W,mode='fullscreen',action='set'}) | fullscreen({W,mode='fullscreen',action='unset'})
small | pin({W,action='enable'}); resize({x=361,y=203,W}); move({x=900,y=600,W}) | pin({W,action='disable'}); resize({x=801,y=503,W}); move({x=97,y=141,W})
elsewhere | move({workspace='7',follow=false,W}) | move({workspace='1',follow=false,W})
theatre | pin({W,action='enable'}); fullscreen({W,mode='maximized',action='set'}) | fullscreen({W,mode='maximized',action='unset'}); pin({W,action='disable'}); resize({x=801,y=503,W}); move({x=97,y=141,W})";

pub const CASES: &[Case] = &[
    ("glass pictures and records are judged right", || {
        let shader = shader_in("ShaderGlass (crt-geom, 60 fps)");
        assert_eq!(shader.as_deref(), Some("crt-geom"));
        for none in ["", " (no input selected)", " ()", " (x"] {
            assert_eq!(shader_in(&format!("ShaderGlass{none}")), None);
        }
        let store = json!({"sessions": {
            "a": {"runtime": "/run/a", "attached": [{"address": "0x1"}]},
            "b": {"runtime": "/run/b", "attached": []}}});
        assert_eq!(attached(&store, Path::new("/run/a")), ["0x1"]);
        assert!(attached(&store, Path::new("/run/b")).is_empty());

        let quarter = |x: usize, y: usize| x / 50 + y / 50 * 2;
        let paint = [[255, 25, 25], [15, 120, 255], [25, 255, 25], [255, 255, 25]];
        let chart = |x: usize, y: usize| paint[quarter(x, y)];
        assert!(all_corners(&made(chart)));
        assert!(all_corners(&made(|x, y| chart(x, y).map(|c| c / 3))));
        for lost in 0..4 {
            // 49 pixels of a colour are not enough.
            let left = |x: usize, y: usize| x % 50 < 7 && y % 50 < 7;
            let kept = |x: usize, y: usize| quarter(x, y) != lost || left(x, y);
            let cut = made(|x, y| if kept(x, y) { chart(x, y) } else { [120; 3] });
            assert!(!all_corners(&cut), "{lost}");
        }
        let red = made(|_, _| [90, 12, 9]);
        assert!(own_colour(&red, 0) && !own_colour(&red, 1));
        assert!(!own_colour(&made(|_, _| [29, 0, 0]), 0));
        assert!(!own_colour(&made(|_, _| [90, 31, 0]), 0));

        let light = |edge: u8, middle: u8| {
            let more = |x, y| if x < 8 || y < 8 { edge } else { middle };
            let on = made(|x, y| [40, 40, 40 + more(x, y)]);
            change(&made(|_, _| [40; 3]), &on)
        };
        assert_eq!(light(6, 1), [6, 1]);
        assert!(lit(light(4, 2)) && !lit(light(3, 0)) && !lit(light(9, 3)));

        let prefix = tempfile::tempdir()?;
        let mut child = Command::new("sleep");
        let child = child.arg("30").env("WINEPREFIX", prefix.path());
        let mut child = child.spawn()?;
        let found = wait(5.0, || (wine(prefix.path()) == [child.id()]).then_some(()));
        let ran = running(child.id());
        child.kill()?;
        let ended = wait(5.0, || (!running(child.id())).then_some(()));
        child.wait()?;
        assert!(found.is_some() && ran && ended.is_some());
        assert!(wine(prefix.path()).is_empty());
        Ok(())
    }),
    ("glass sources and settings are judged right", || {
        let told = |what: &str| format!("an error\n==== Config parsing result:\n\n{what}\n");
        assert!(config_errors(&told("config ok"))?.is_empty());
        let plugin = told("unknown config key 'plugin.hyprglass.x'");
        assert!(config_errors(&plugin)?.is_empty());
        let other = told("unknown config key 'x'");
        assert_eq!(config_errors(&other)?, ["unknown config key 'x'"]);
        assert!(config_errors("Hyprland crashed").is_err());

        let header = text(WINECAP).replace("+#define MIOS_", "#define ");
        assert!(wrong_commands(text(WINECAP), &header).is_empty());
        let next = "#define IDM_SHADER_NEXT ";
        let other = header.replace(next, &format!("{next}1"));
        assert_eq!(wrong_commands(text(WINECAP), &other), ["IDM_SHADER_NEXT"]);
        let longer = Regex::new(&format!(r"({next}\d+)"))?.replace(&header, "${1}0");
        assert_eq!(wrong_commands(text(WINECAP), &longer), ["IDM_SHADER_NEXT"]);

        // The patterns turned into code are a good source; each lost line is noticed.
        let code = NO_LIMIT.replace(r"\s*", " ").replace(r"\b", "");
        let code = code.replace('\\', "");
        let without = |lost: usize| {
            let kept = code.lines().enumerate().filter(move |(n, _)| *n != lost);
            let kept: Vec<_> = kept.map(|(_, line)| line).collect();
            limits(|file| {
                let own = kept.iter().filter(|line| line.starts_with(file));
                Ok(own.copied().collect::<Vec<_>>().join("\n"))
            })
        };
        assert_eq!(without(99)?, [""; 0]);
        for (lost, line) in NO_LIMIT.lines().enumerate() {
            assert_eq!(without(lost)?, [line]);
        }
        let throttled = |_: &str| Ok(code.replace("fps > 0", "fps >= 0"));
        assert_eq!(limits(throttled)?.len(), 2);
        let optics = "\0void main() { float tabLight; if (shapeMode == 0 && hasMask) if (shapeMode == 0 && cornerSdf > 0.0) discard; }\0";
        whole_controls(optics)?;
        for cut in ["== 0 && hasMask", "== 0 && cornerSdf", "tabLight"] {
            assert!(whole_controls(&optics.replace(cut, "x")).is_err());
        }
        Ok(())
    }),
    ("the installed hyprglass is MiOS' own build", || {
        whole_controls(&own_build("hyprglass", "plugin:hyprglass:edge_pass plugin:hyprglass:edge_pass_width plugin:hyprglass:fade_gamma mios_hyprglass_draw_shape_v1 HyprGlassEdge")?)
    }),
    ("the installed hyprbars is MiOS' own build", || {
        own_build("hyprbars", "plugin:hyprbars:glass_plugin plugin:hyprbars:button_glass mios_hyprglass_draw_shape_v1 hyprbars:mobile").map(drop)
    }),
    ("the compositor accepts the session's settings", || {
        needs(&["Hyprland"])?;
        let dir = tempfile::tempdir()?;
        let session = repo().join("usr/share/mios/hyprland/session.lua");
        let check = run("Hyprland").args(["--verify-config", "-c"]);
        let check = check.args([session]).env("XDG_RUNTIME_DIR", dir.path());
        let told = check.done()?;
        assert_eq!(config_errors(&(told.out + &told.err))?, [""; 0]);
        Ok(())
    }),
    ("the compositor's render events keep their order", || {
        needs(&["c++", "pkg-config"])?;
        let source = build("MIOS_HYPRLAND_SOURCE", "/usr/include/hyprland")?;
        let source = fs::canonicalize(source)?.join("src");
        needs_path(source.join("desktop/DesktopTypes.hpp"))?;
        let flags = ["--cflags", "--libs", "hyprutils"];
        let flags = run("pkg-config").args(flags).ok()?;
        let dir = tempfile::tempdir()?;
        for folder in ["desktop", "helpers"] {
            symlink(source.join(folder), dir.path().join(folder))?;
        }
        let patch = text("usr/share/mios/hyprland/patches/hyprland-surface-decorations.patch");
        let new = patch.split_once("diff --git a/src/render/Renderer.hpp");
        let new = new.ok_or("another patch")?.0.lines();
        let new = new.filter_map(|line| line.strip_prefix('+'));
        let header: Vec<_> = new.filter(|line| !line.starts_with("++")).collect();
        let file = dir.path().join("render/SurfaceDecorations.hpp");
        write(&file, &header.join("\n"));
        let test = repo().join("tests/fixtures/surface_decorations.cpp");
        let compile = run("c++").args(["-std=c++23", "-I.", "-o", "test"]);
        let compile = compile.args([test]).args(flags.split_whitespace());
        compile.dir(dir.path()).limit(300).ok()?;
        run(dir.path().join("test")).ok().map(drop)
    }),
    ("the WineCap patches fit ShaderGlass' sources", || {
        let url = word("shaderglass.source_repository");
        let (source, scratch) = checkout("MIOS_SHADERGLASS_SRC", url)?;
        let header = git(&source, &["show", "HEAD:ShaderGlass/resource.h"]).ok()?;
        assert_eq!(wrong_commands(text(WINECAP), &header), [""; 0]);

        // The head, the newest release, the pinned one and the installed one.
        let pin = setting(&["build", "pins", word("shaderglass.bake.pin")]);
        let [prefix, pin] = ["tag_prefix", "version"].map(|key| pin[key].as_str().unwrap());
        let tags = git(&source, &["tag", "--sort=-v:refname"]).ok()?;
        let newest = tags.lines().next().ok_or("no release tags")?;
        let mut versions = vec!["HEAD".into(), newest.into(), format!("{prefix}{pin}")];
        let record = Path::new(word("shaderglass.install_dir")).join("INSTALLED.json");
        if let Ok(record) = fs::read(record) {
            let record: Value = serde_json::from_slice(&record)?;
            versions.push(record["source_commit"].as_str().ok_or("no commit")?.into());
        }
        // Only a private index is written, never the checkout.
        let index = scratch.path().join("index");
        let apply = |version: &str, patch: &Path| {
            let read = git(&source, &["read-tree", version]);
            read.env("GIT_INDEX_FILE", &index).ok()?;
            let apply = git(&source, &["apply", "--cached", "--check"]);
            apply.args([patch]).env("GIT_INDEX_FILE", &index).ok()
        };
        let patches = setting(&["desktop", "shaderglass", "winecap", "patches"]);
        for patch in patches.as_array().ok_or("no patches")? {
            let patch = repo().join(patch.as_str().ok_or("no patch")?);
            for version in &versions {
                apply(version, &patch).map_err(|e| format!("{version}: {e}"))?;
            }
        }
        let line = " #include <gio/gunixfdlist.h>";
        let bad = text(WINECAP).replacen(line, " #include <gio/other.h>", 1);
        let file = scratch.path().join("bad.patch");
        write(&file, &bad);
        let refused = apply("HEAD", &file).unwrap_err().to_string();
        has(&refused, &["does not apply"])
    }),
    ("hyprglass takes a rate of 0 as no limit", || {
        let own = |key: &str| word(&format!("hyprland.hyprglass.{key}"));
        let (source, _scratch) = checkout("MIOS_HYPRGLASS_SRC", own("source_repository"))?;
        let at = |file: String| git(&source, &["show", &file]).ok();
        // The build takes the commit hyprpm.toml pins for the Hyprland release, else HEAD.
        let tag = format!("refs/tags/v{}", own("hyprland_version"));
        let ask = ["ls-remote", own("hyprland_repository"), &tag];
        let told = git(&source, &ask).args([format!("{tag}^{{}}")]).ok()?;
        let release = told.lines().last().ok_or("Hyprland has no such release")?;
        let release = release.split('\t').next();
        let file: toml::Table = at("HEAD:hyprpm.toml".into())?.parse()?;
        let pins = file["repository"].get("commit_pins");
        let pins = pins.and_then(|pins| pins.as_array()).into_iter().flatten();
        let mut pins = pins.filter(|pin| pin[0].as_str() == release);
        let pinned = pins.next().and_then(|pin| pin[1].as_str());
        for version in ["HEAD"].into_iter().chain(pinned) {
            let source = |file: &str| at(format!("{version}:src/{file}"));
            assert_eq!(limits(source)?, [""; 0], "hyprglass {version}");
            let old = "windows:live_resample_fps";
            let renamed = |file: &str| Ok(source(file)?.replace(old, "windows:rate"));
            assert_eq!(limits(renamed)?.len(), 1);
        }
        Ok(())
    }),
    ("a window keeps its shader", || {
        needs_path(word("hyprland.hypr3d.path"))?;
        let mut glass = Glass::open()?;
        // An odd size would show a pane that is one pixel off.
        glass.aim(TARGET, &filled("30;60;220"), [97, 141, 801, 503])?;
        let default = glass.profile()?;

        // Control: with saving off, a picked shader is lost with its pane.
        let settings = fs::read_to_string(glass.session.out.join("mios.toml"))?;
        let (args, env) = (Vec::new(), Vec::new());
        let plan = Plan {
            settings,
            args,
            env,
        };
        let plan = plan.set("desktop.shaderglass.state", "persist", "false");
        let forgets = glass.session.out.join("forgets.toml");
        write(&forgets, &plan.settings);
        glass.supervise("forgets", Some(&forgets))?;
        let first = glass.attach()?;
        glass.pick()?;
        glass.detach()?;
        glass.attach()?;
        let shows = |glass: &Glass, shader: &str, when: &str| {
            let same = || glass.shader().as_deref() == Some(shader);
            glass.until(20.0, &format!("{shader} {when}"), same)
        };
        shows(&glass, &first, "in a new pane, with saving off")?;
        glass.detach()?;
        glass.quit()?;

        glass.supervise("keeps", None)?;
        glass.command("attach")?;
        let first = glass.shader_after("", 90.0)?;
        let floats = |one: Value| one["floating"] == true && one["pinned"] == true;
        let floats = || glass.window().is_some_and(floats);
        glass.until(10.0, "a floating, pinned pane", floats)?;
        let pid = glass.pane("pid");
        glass.keeps("at first", 10.0, &pid, &first)?;
        let commands = |glass: &Glass| {
            let ready = || glass.pane("command_channel") == true;
            glass.until(20.0, "a WineCap that takes commands", ready)
        };
        commands(&glass)?;
        let told = glass.command("cycle")?;
        let ran = told["via"] == "winecap" && told["shader"].is_string();
        assert!(ran, "cycle: {told}");
        let shader = glass.shader_after(&first, 15.0)?;
        glass.saved(&shader, &default)?;

        let same = || glass.pane("pid") == pid && glass.shader().as_ref() == Some(&shader);
        for state in STATES.lines() {
            let [name, enter, leave] = [0, 1, 2].map(|n| state.split(" | ").nth(n).unwrap());
            let room = |open: bool| {
                glass.session.toggle_room()?;
                let seen = || glass.ask("status")["hypr3d_room"] == open;
                glass.until(20.0, &format!("the 3D room open: {open}"), seen)
            };
            if name == "theatre" {
                room(true)?;
            }
            glass.change(enter)?;
            pause(if name == "theatre" { 3.0 } else { 2.0 });
            match name {
                "theatre" => glass.until(0.0, name, || glass.pane("pid") == pid)?,
                "elsewhere" => glass.until(0.0, name, same)?,
                _ => glass.keeps(name, 6.0, &pid, &shader)?,
            }
            glass.change(leave)?;
            pause(2.0);
            if name == "theatre" {
                room(false)?;
            }
            glass.keeps(&format!("after {name}"), 10.0, &pid, &shader)?;
        }

        glass.detach()?;
        glass.saved(&shader, &default)?;
        glass.attach()?;
        let new = || glass.pane("pid") != pid && glass.pane("profile").is_string();
        glass.until(0.0, "a new pane with the profile", new)?;
        shows(&glass, &shader, "in a new pane")?;

        let kill = |pid: &Value| signal(pid.as_u64().unwrap() as u32, "KILL");
        let pid = glass.pane("pid");
        kill(&pid);
        let shown = || glass.pane("window").is_string();
        let new = || glass.pane("restarts") == 1 && glass.pane("pid") != pid && shown();
        glass.until(90.0, "a killed ShaderGlass started again", new)?;
        let same = || glass.shader().as_ref() == Some(&shader);
        glass.until(30.0, "the shader after ShaderGlass was killed", same)?;

        // As when its unit is killed: the supervisor and its Wine programs.
        let (pid, window) = (glass.pane("pid"), glass.pane("window"));
        signal(glass.supervisor, "KILL");
        glass.session.stop(glass.supervisor);
        kill(&pid);
        let gone = || glass.session.window(window.as_str().unwrap()).is_none();
        glass.until(20.0, "a killed pane gone", gone)?;
        let runtime = glass.session.runtime.clone();
        let left = |glass: &Glass| attached(&glass.store(), &runtime);
        let recorded = || left(&glass).contains(&json!(glass.target));
        glass.until(0.0, "a record of the pane", recorded)?;
        glass.supervise("resumes", None)?;
        glass.shader_after("", 90.0)?;
        shows(&glass, &shader, "after the supervisor was killed")?;

        let [on, off] = glass.pick()?;
        let picked = glass.shader().ok_or("no shader")?;
        assert!(on["setup"] == true && on["menu"] == true, "{on}");
        let hidden = off["setup"] == false && off["menu"] == false;
        assert!(hidden && off["saved"] == true, "{off}");
        glass.saved(&picked, &default)?;
        glass.until(0.0, "a hidden menu", || glass.pane("menu") == false)?;
        glass.keeps("after setup", 10.0, &glass.pane("pid"), &picked)?;
        glass.detach()?;
        glass.attach()?;
        shows(&glass, &picked, "after it was picked")?;

        // Another session writes the shared store; this one's next save keeps that.
        commands(&glass)?;
        let other = glass.home.at("other-session");
        fs::create_dir(&other)?;
        let mut store = glass.store();
        store["classes"]["org.other"] = json!({"profile": "x.sgp", "shader": "x", "saved_ms": 1});
        store["sessions"]["overlay-other"] = json!({"runtime": other, "attached": [
            {"address": "0xdead", "pid": 1, "stable_id": "", "class": "org.other", "setup": false}]});
        let new = glass.home.at("state.new");
        write(&new, &store.to_string());
        fs::rename(new, glass.store_file())?;
        let told = glass.ask("cycle");
        assert!(told["ok"] == true && told["shader"].is_string(), "{told}");
        let shader = glass.shader_after(&picked, 15.0)?;
        pause(1.0);
        glass.saved(&shader, &default)?;
        let class = || glass.store()["classes"]["org.other"].is_object();
        glass.until(0.0, "the other session's shader", class)?;
        let pane = || attached(&glass.store(), &other) == ["0xdead"];
        glass.until(0.0, "the other session's pane", pane)?;
        glass.quit()?;
        glass.until(0.0, "nothing to resume", || left(&glass).is_empty())?;
        glass.saved(&shader, &default)?;
        glass.session.close()
    }),
    ("a pane shows all of its own window and no other", || {
        let mut glass = Glass::open()?;
        glass.supervise("supervisor", None)?;
        let wide = [400, 180, 1100, 700];
        glass.aim(TARGET, &drawn(CORNERS), wide)?;
        glass.command("attach")?;
        glass.shader_after("", 90.0)?;
        // The capture, the shader and every new size need this long to reach the screen; the bare window looks alike.
        pause(5.0);
        let whole = |name: &str, seconds: f64| {
            let good = || glass.picture(name).is_ok_and(|p| all_corners(&p));
            let seen = || glass.pane("window").is_string() && good();
            glass.until(seconds, &format!("all corners: {name}"), seen)
        };
        for (name, place) in [("wide", wide), ("portrait", [80, 60, 700, 950])] {
            glass.change(&at(place))?;
            pause(3.0);
            whole(name, 12.0)?;
        }
        let through = word("shaderglass.window.passthrough_tag");
        for (state, setup) in [("setup", true), ("overlay", false)] {
            assert_eq!(glass.command("setup")?["setup"], setup);
            pause(2.0);
            glass.until(0.0, state, || glass.pane("state") == state)?;
            let tags = glass.window().ok_or("no pane")?["tags"].clone();
            let tags: Vec<String> = serde_json::from_value(tags)?;
            let passes = tags.iter().any(|tag| tag.trim_end_matches('*') == through);
            assert_eq!(passes, !setup, "who gets the input in {state}: {tags:?}");
        }
        whole("after setup", 0.0)?;
        let pane = glass.pane("window");
        let source = glass.session.window(&glass.target).ok_or("no target")?;
        signal(source["pid"].as_u64().ok_or("no pid")? as u32, "TERM");
        let gone = || glass.session.window(pane.as_str().unwrap()).is_none();
        glass.until(12.0, "the pane closed with its window", gone)?;
        let idle = || glass.ask("status")["panes"] == json!([]);
        glass.until(20.0, "no pane left", idle)?;

        // A capture that is restored must not take the next window's request.
        let [red, green] = ["255;15;15", "15;255;15"].map(filled);
        glass.aim("mios-glass-red", &red, [80, 160, 800, 650])?;
        let red = glass.target.clone();
        glass.aim("mios-glass-green", &green, [1040, 160, 800, 650])?;
        let green = std::mem::replace(&mut glass.target, red.clone());
        glass.attach()?;
        pause(5.0);
        glass.detach()?;
        glass.attach()?;
        pause(3.0);
        glass.no_requests()?;
        glass.target = green.clone();
        glass.attach()?;
        pause(5.0);
        for (colour, target) in [red, green].into_iter().enumerate() {
            glass.target = target;
            let picture = glass.picture(["red", "green"][colour])?;
            let seen = picture.mean();
            assert!(own_colour(&picture, colour), "window {colour}: {seen:?}");
        }
        glass.no_requests()?;
        glass.quit()?;
        glass.session.close()
    }),
    ("a ShaderGlass pane floats on a phone-sized output", || {
        needs(&["alacritty"])?;
        let class = word("shaderglass.window.class").replace(['^', '(', ')', '$', '\\'], "");
        let mut session = Plan::default()
            .set("desktop.scaling", "mobile_short_side_px", "8192")
            .set("desktop.scaling", "mobile_max_long_side_px", "16384")
            .open()?;
        let file = session.runtime.join("mios-mobile-outputs.json");
        let mobile = || {
            let told: Value = serde_json::from_slice(&fs::read(&file).ok()?).ok()?;
            let mut all = told["outputs"].as_object()?.values();
            all.any(|one| one["mobile"] == true).then_some(())
        };
        wait(10.0, mobile).ok_or("the output is not a mobile one")?;
        let pane = show(&mut session, &class, "ShaderGlass (mobile)", "sleep 600")?;
        // Control: any other window is tiled there.
        let other = show(&mut session, "mios-glass-other", "other", "sleep 600")?;
        pause(0.5);
        for (window, up) in [(pane, true), (other, false)] {
            let window = session.window(&window).ok_or("a window is gone")?;
            let seen = [&window["floating"], &window["pinned"]];
            assert_eq!(seen, [up; 2], "floating, pinned: {window}");
        }
        session.close()
    }),
    ("every window shows the edge light", || {
        needs(&["alacritty", "grim"])?;
        let plugin = format!("{:?}", plugin("hyprglass")?);
        // One picture pixel for each logical one: the light is a few pixels wide.
        let mut session = Plan::default()
            .args(&["--layout", "window"])
            .set("desktop.nested", "scale_mode", "\"native\"")
            .set("desktop.hyprland.hyprglass", "path", &plugin)
            .open()?;
        // The session's own terminal opens late, and must not cover the windows of this case.
        wait(20.0, || session.windows().first().cloned());
        for window in session.windows() {
            change_window(&session, window["address"].as_str().unwrap(), "close({W})")?;
        }
        let empty = || session.windows().is_empty().then_some(());
        wait(10.0, empty).ok_or("a window stayed")?;
        // One tiled window; the two that float over it leave its edges and its middle free.
        let (width, height) = session.size();
        let part = |all: f64, share: f64| (all * share) as i32;
        let mut windows = Vec::new();
        for left in [0.0, 0.08, 0.72] {
            let window = show(&mut session, "mios-edge", "edge", &filled("30;60;90"))?;
            let (x, y) = (part(width, left), part(height, 0.3));
            let floats = at([x, y, part(width, 0.2), part(height, 0.4)]);
            let floats = format!("float({{action='enable',W}}); {floats}");
            let tiled = "float({action='disable',W})";
            let calls = if left > 0.0 { &floats } else { tiled };
            change_window(&session, &window, calls)?;
            windows.push(window);
        }
        let look = |name: &str| -> Fallible<Vec<[u8; 2]>> {
            let shot = |gain: &str| {
                let gain_is = format!("{{edge_pass = {gain}}}");
                session.eval(&format!("hl.plugin.hyprglass.config({gain_is})"))?;
                pause(1.2);
                session.picture(&format!("{name}-{gain}"))
            };
            let (off, on) = (shot("0")?, shot("1.0")?);
            let each = |one: &String| {
                let part = |shot| crop(&session, shot, one);
                Ok(change(&part(&off)?, &part(&on)?))
            };
            windows.iter().map(each).collect()
        };
        let seen = look("edge")?;
        let all = seen.iter().all(|one| lit(*one));
        assert!(all, "edge and middle of each window: {seen:?}");
        // Control: a window without glass is seen to have no light.
        change_window(&session, &windows[1], "tag({tag='+hyprglass_disabled',W})")?;
        let seen = look("excluded")?;
        let only = lit(seen[0]) && !lit(seen[1]) && lit(seen[2]);
        assert!(only, "the second has no glass: {seen:?}");
        session.close()
    }),
    ("closing or losing captured windows ends nothing", || {
        needs(&["alacritty", "quickshell"])?;
        let mut session = Session::open()?;
        let capture = |session: &mut Session, name: &str| {
            let mut shell = session.command("quickshell");
            shell.env("QT_QPA_PLATFORM", "wayland").arg("--path");
            shell.arg(repo().join("tests/fixtures/capture-windows.qml"));
            session.start(name, &mut shell)
        };
        let survived = |session: &Session, name: &str, client: u32| {
            let compositor = running(session.pid) && session.alive();
            let log = session.log(name);
            assert!(compositor, "the compositor ended: {name}\n{log}");
            assert!(running(client), "the client ended: {name}\n{log}");
        };
        let window = |session: &mut Session| show(session, "mios-captured", "x", "sleep 600");
        let client = capture(&mut session, "closed")?;
        pause(1.5);
        for _ in 0..6 {
            let window = window(&mut session)?;
            pause(0.4);
            change_window(&session, &window, "close({W})")?;
            pause(0.3);
            survived(&session, "closed", client);
        }
        pause(1.0);
        survived(&session, "closed", client);
        session.stop(client);

        // A pinned window whose output goes away has none, and is captured then.
        let windows = [window(&mut session)?, window(&mut session)?];
        session.ctl(&["output", "create", "headless", "MIOS-GONE"]);
        let made = || {
            let all = session.json("monitors");
            let mut all = all.as_array()?.iter();
            let one = all.find(|one| one["name"] == "MIOS-GONE")?;
            one["activeWorkspace"]["name"].as_str().map(String::from)
        };
        let desk = wait(5.0, made).ok_or("no second output")?;
        let client = capture(&mut session, "before")?;
        for window in &windows {
            let there = format!("move({{workspace='{desk}',W,follow=false}})");
            change_window(&session, window, &there)?;
        }
        let pin = "float({action='enable',W}); pin({action='enable',W})";
        change_window(&session, &windows[1], pin)?;
        pause(1.0);
        session.ctl(&["output", "remove", "MIOS-GONE"]);
        pause(1.5);
        session.stop(client);
        let client = capture(&mut session, "orphan")?;
        pause(3.0);
        survived(&session, "orphan", client);
        session.close()
    }),
];
