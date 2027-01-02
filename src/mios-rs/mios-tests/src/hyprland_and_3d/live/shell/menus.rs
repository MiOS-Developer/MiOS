// AI-hint: Live tests of the global application menus in a private session: an app's menus as pills in the top bar, reached with a real pointer and real keys, and what the exporter makes of every kind of menu and of real apps.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/shell.rs, src/mios-rs/mios-tests/src/dock_and_shell_qml/app_menus.rs, src/mios-rs/miosd/src/appmenu.rs, usr/share/mios/quickshell/AppMenu.qml, usr/share/mios/hyprland/plugins/mios-appmenu/main.cpp, tests/fixtures/shell-appmenu, tests/fixtures/appmenu-global
//! `MIOS_APPMENU_SO` names another build of the compositor plugin and `MIOS_APPMENU_CASES=obs,zen` picks real apps.
//! To see the faults of before: `MIOS_QS_OLD_QML`, the Nested.qml of a shell without app menus, and `MIOS_MIOSD_OLD`,
//! a miosd from before toggles, shortcuts and the plugin.
use super::*;

const MENUS: [&str; 2] = ["appmenu", "state"];
const ITEMS: &str = "clock,fps,workspaces,app_menu";
const PLUGIN: &str = "desktop.hyprland.mios-appmenu";

/// Ends every process with this in its environment when it is dropped.
struct Swept(String);
impl Drop for Swept {
    fn drop(&mut self) {
        end_all(|| processes(&self.0));
    }
}
/// The answer once it fits; a failure tells the last one.
fn once(
    seconds: f64,
    what: &str,
    ask: impl Fn() -> Value,
    fits: impl Fn(&Value) -> bool,
) -> Fallible<Value> {
    let found = wait(seconds, || Some(ask()).filter(&fits));
    let late = || format!("not in {seconds} s: {what}; seen: {}", ask());
    Ok(found.ok_or_else(late)?)
}
/// The session's list of outputs with every one a desktop, and whether one was a phone.
fn as_desktop(outputs: &str) -> (Value, bool) {
    let none = json!({"version": 1, "outputs": {}, "config": {}});
    let mut all: Value = serde_json::from_str(outputs).unwrap_or(none);
    let mut phone = false;
    let each = all["outputs"].as_object_mut().into_iter().flatten();
    for (_, output) in each {
        phone |= output["mobile"] == true;
        output["mobile"] = false.into();
    }
    (all, phone)
}

/// A session with a bus of its own, on which this miosd exports the menus of the focused window.
struct Desk {
    /// What runs on that bus. It comes first, so that it has ended before the session does.
    on_bus: Swept,
    s: Session,
    miosd: PathBuf,
    quickshell: String,
    /// Whether the session takes its narrow output for a phone, which shows no app menus.
    phone: bool,
    /// A real keyboard, if keys are tried.
    keyboard: Option<PathBuf>,
}
impl Desk {
    fn open(plan: Plan, miosd: PathBuf, accessible: bool) -> Fallible<Desk> {
        let quickshell = quickshell()?;
        needs(&["dbus-daemon", "gdbus"])?;
        if accessible {
            needs_path(ACCESSIBILITY[0])?;
            needs_path(ACCESSIBILITY[1])?;
        }
        let mut desk = Desk::begin(plan.open()?, miosd, quickshell)?;
        if accessible {
            desk.accessibility()?;
        }
        desk.export()?;
        Ok(desk)
    }
    fn begin(mut s: Session, miosd: PathBuf, quickshell: String) -> Fallible<Desk> {
        desktop_is_up(&s)?;
        for name in [
            "NO_AT_BRIDGE",
            "GTK_MODULES",
            "QT_QPA_PLATFORM",
            "GDK_BACKEND",
        ] {
            s.host.env.remove(name);
        }
        private_bus(&mut s)?;
        let name = "DBUS_SESSION_BUS_ADDRESS";
        let on_bus = Swept(format!("{name}={}", s.host.env[name]));
        let outputs = fs::read_to_string(s.runtime.join("mios-mobile-outputs.json"));
        let (outputs, phone) = as_desktop(&outputs.unwrap_or_default());
        write(&s.out.join("desktop-outputs.json"), &outputs.to_string());
        Ok(Desk {
            on_bus,
            s,
            miosd,
            quickshell,
            phone,
            keyboard: None,
        })
    }
    /// The accessibility bus and its registry. A bare dbus-daemon may not start them itself.
    fn accessibility(&mut self) -> Check {
        let mut bus = self.s.command(ACCESSIBILITY[0]);
        bus.arg("--launch-immediately");
        self.s.start("a11y-bus", &mut bus)?;
        let owned = "org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner org.a11y.Bus";
        let address = "org.a11y.Bus --object-path /org/a11y/bus --method org.a11y.Bus.GetAddress";
        let ask = |s: &Session, what: &str| {
            let call = s.run("gdbus").args(["call", "--session", "--dest"]);
            call.args(what.split(' ')).ok()
        };
        until(5.0, "the accessibility bus is up", || {
            ask(&self.s, owned).is_ok_and(|told| told.trim() == "(true,)")
        })?;
        let told = ask(&self.s, address)?;
        let address = told.split('\'').nth(1).ok_or("no accessibility bus")?;
        let mut registry = self.s.command(ACCESSIBILITY[1]);
        registry.env("AT_SPI_BUS_ADDRESS", address);
        self.s.start("a11y-registry", &mut registry)?;
        pause(1.0);
        Ok(())
    }
    fn export(&mut self) -> Check {
        let mut exporter = self.s.command(&self.miosd);
        exporter.args(["appmenu", "serve"]);
        self.s.start("exporter", &mut exporter)?;
        pause(1.5);
        Ok(())
    }
    /// The shell under test. `desktop` tells it that no output is a phone.
    fn bar(&self, name: &str, qml: &str, items: &str, desktop: bool) -> Shell {
        let shell = Shell::new(name, &self.quickshell, qml)
            .env("MIOS_NESTED_TOPBAR_ITEMS", items)
            .env("MIOS_MIOSD", self.miosd.display());
        let outputs = self.s.out.join("desktop-outputs.json");
        match desktop {
            true => shell.env("MIOS_MOBILE_OUTPUTS_JSON", outputs.display()),
            false => shell,
        }
    }
    /// What the exporter says of the focused window.
    fn exported(&self) -> Value {
        let file = fs::read_to_string(self.s.runtime.join("mios/appmenu.json"));
        serde_json::from_str(&file.unwrap_or_default()).unwrap_or_default()
    }
    fn activate(&self, exported: &Value, target: &Value) -> Run {
        let of = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let run = self.s.run(&self.miosd).args(["appmenu", "activate"]);
        run.args([of(&exported["app_id"]), of(target)])
            .args(["--window", &of(&exported["address"])])
    }
    /// Opens the GTK 3 app under this name and gives it the focus; its address.
    fn gtk_app(&mut self, id: &str, marker: &Path, more: &[&str]) -> Fallible<String> {
        let app = repo().join("tests/fixtures/shell-appmenu/menu_app.py");
        let mut command = self.s.command("python3");
        command.arg("-I").arg(app).arg(id).arg(marker).args(more);
        // Without NO_AT_BRIDGE it would start an accessibility bus.
        command.envs([("GDK_BACKEND", "wayland"), ("NO_AT_BRIDGE", "1")]);
        let address = self.s.opened(id, &mut command)?;
        self.s.focus(&address)?;
        Ok(address)
    }
    fn close(self) -> Check {
        let Desk { on_bus, s, .. } = self;
        drop(on_bus);
        s.close()
    }
}
/// Fedora's at-spi2-core has both.
const ACCESSIBILITY: [&str; 2] = [
    "/usr/libexec/at-spi-bus-launcher",
    "/usr/libexec/at-spi2-registryd",
];

fn labels(exported: &Value) -> Vec<&str> {
    let menus = exported["menus"].as_array().into_iter().flatten();
    menus.filter_map(|one| one["label"].as_str()).collect()
}
/// Skips without these modules of the python3 that starts the apps.
fn needs_python(import: &str) -> Check {
    match run("python3").args(["-I", "-c", import]).done()?.code {
        0 => Ok(()),
        _ => skip(format!("needs a python3 that can {import}")),
    }
}
const GTK3: &str = "import gi; gi.require_version('Gtk', '3.0'); from gi.repository import Gtk";
const GTK4: &str = "import gi; gi.require_version('Gtk', '4.0'); from gi.repository import Gtk";
const QT: &str = "import importlib.util as u, sys; sys.exit(0 if u.find_spec('PySide6') or u.find_spec('PyQt6') else 1)";

// One app's menus in the top bar.

const APP: &str = "org.mios.MenuFixture";
const BARE: &str = "org.mios.MenuFixtureBare";

fn menus_show_as_pills() -> Check {
    Host::here()?;
    needs_python(GTK3)?;
    let folder = tempfile::tempdir()?;
    let pointer = Pointer::build(folder.path())?;
    let mut desk = Desk::open(Plan::default(), program("/usr/bin/miosd")?, false)?;
    let nested = qml("Nested.qml");
    let bar = desk.bar("bar", &nested, ITEMS, true);
    bar.start(&mut desk.s, &MENUS, Value::is_object)?;

    let marker = desk.s.out.join("marker");
    let app = desk.gtk_app(APP, &marker, &[])?;
    let exports = |one: &Value| one["app_id"] == APP && !labels(one).is_empty();
    let menus = once(15.0, "the app's menus", || desk.exported(), exports)?;
    each!(menus;
        "they are read from GTK" => menus["source"] == "gtk",
        "they are File and View" => labels(&menus) == ["File", "View"],
        "they belong to the app's window" => menus["address"] == *app
    )?;
    let state = |desk: &Desk, bar: &Shell| bar.ask(&desk.s, &MENUS);
    let shows = |one: &Value| {
        one["app_id"] == APP && one["visible"] == true && one["menus"] == json!(["File", "View"])
    };
    let shown = once(8.0, "a pill for each menu", || state(&desk, &bar), shows)?;
    let all = desk.s.json("layers");
    each!(all; "the pills have their layer" => !layers(&all, &["mios-appmenu"]).is_empty())?;

    bar.ask(&desk.s, &["appmenu", "openMenu", "0"]);
    pause(1.0);
    let open = state(&desk, &bar);
    each!(open;
        "the first menu is open" => open["open_menu"] == 0,
        "it has grown" => open["dropdown"].as_f64() > Some(0.5)
    )?;
    bar.ask(&desk.s, &["appmenu", "close"]);

    let item = |label: &str| named(&menus["menus"][0]["items"], "label", label);
    let (mark, disabled) = (item("Mark"), item("Disabled"));
    each!((&mark, &disabled);
        "Mark is enabled" => mark["enabled"] == true,
        "Disabled is there and disabled" => disabled.is_object() && disabled["enabled"] != true
    )?;
    desk.activate(&menus, &mark["id"]).ok()?;
    until(5.0, "the activated item reaches the app", || {
        marker.is_file()
    })?;
    fs::remove_file(&marker)?;
    click_through(&desk.s, &bar, &shown, &pointer, &marker)?;
    bar.ask(&desk.s, &["appmenu", "close"]);

    desk.gtk_app(BARE, &desk.s.out.join("marker-bare"), &["--no-menus"])?;
    let bare = |one: &Value| one["app_id"] == BARE && labels(one).is_empty();
    once(15.0, "no menus of a bare app", || desk.exported(), bare)?;
    let bare = |one: &Value| one["app_id"] == BARE;
    let seen = once(8.0, "the bare app's name", || state(&desk, &bar), bare)?;
    let only_name = seen["visible"] == true && seen["menus"] == json!([]);
    each!(seen; "an app without menus shows its name only" => only_name)?;
    desk.s.focus(&app)?;
    once(8.0, "the pills are back", || state(&desk, &bar), shows)?;

    let mut hidden = vec![("without app_menu", "clock,fps,workspaces", true)];
    if desk.phone {
        hidden.push(("on a phone's output", ITEMS, false));
    }
    for (what, items, desktop) in hidden {
        let bar = desk.bar("hidden", &nested, items, desktop);
        bar.start(&mut desk.s, &MENUS, Value::is_object)?;
        let ours = |one: &Value| one["app_id"] == APP;
        let seen = once(8.0, "the shell sees the app", || state(&desk, &bar), ours)?;
        each!(seen; &format!("{what} the pills stay hidden") => seen["visible"] != true)?;
    }
    desk.close()
}
/// Opens the first menu with a real click on its pill, then clicks its first item, which reaches the app.
fn click_through(
    s: &Session,
    bar: &Shell,
    state: &Value,
    pointer: &Pointer,
    marker: &Path,
) -> Check {
    let output = s.monitor();
    let place = layers(&s.json("layers"), &["mios-appmenu"]);
    let [left, top, _, height] = *place.first().ok_or("no pills")?;
    let of = |key: &str, or: f64| state[key].as_f64().unwrap_or(or);
    let y = top + height.min(40.0) / 2.0;
    let mut x = left + of("row_left", 8.0);
    let right = x + of("width", 300.0);
    let open = || bar.ask(s, &MENUS)["open_menu"].as_i64().unwrap_or(-1);
    // The shell does not tell where a pill is: go along the row until one opens.
    while x < right {
        pointer.enter(s, &output, [x, y], "click")?;
        pause(0.35);
        if open() >= 0 {
            break;
        }
        x += 6.0;
    }
    each!((x, y, open()); "the first pill a real click meets opens File" => open() == 0)?;
    pause(0.6);
    for down in (14..140).step_by(6) {
        if open() != 0 {
            pointer.enter(s, &output, [x, y], "click")?;
            pause(0.6);
        }
        let item = [x + 30.0, y + f64::from(down)];
        pointer.act(s, &output, item, "hover")?;
        pause(0.25);
        pointer.act(s, &output, item, "click")?;
        if wait(1.2, || marker.is_file().then_some(())).is_some() {
            return Ok(());
        }
    }
    Err("no real click on an open menu reaches the app".into())
}
fn older_shell_has_no_menus() -> Check {
    Host::here()?;
    let old = needs_env("MIOS_QS_OLD_QML", "the Nested.qml without app menus")?;
    needs_python(GTK3)?;
    let mut desk = Desk::open(Plan::default(), program("/usr/bin/miosd")?, false)?;
    let marker = desk.s.out.join("marker");
    desk.gtk_app(APP, &marker, &[])?;
    let bar = desk.bar("old", &old, ITEMS, true);
    bar.start(&mut desk.s, &STATE, |told| !told.is_null())?;
    pause(1.0);
    let (told, all) = (bar.ask(&desk.s, &MENUS), desk.s.json("layers"));
    each!((&told, &all);
        "it has no app menu call" => told.is_null(),
        "it has no app menu layer" => layers(&all, &["mios-appmenu"]).is_empty()
    )?;
    desk.close()
}

// Every kind of menu, and real apps.

/// An app to open. In its texts {own} is a folder of its own, {marker} the file it writes activations to, {fixtures}
/// tests/fixtures/appmenu-global, {built} the folder of the built ones and {wine} a Wine prefix.
#[derive(Clone, Copy)]
struct App {
    name: &'static str,
    command: &'static str,
    class: &'static str,
    /// NAME=value words.
    env: &'static str,
    /// What its python3 must be able to import.
    import: &'static str,
    /// A file it finds in its folder.
    file: (&'static str, &'static str),
    /// The item to activate, and how that shows: "window" (a new one), "pressed" (no error) or this text in the marker.
    pick: (&'static [&'static str], &'static str),
}
/// An app that needs nothing more and has no item to try.
const PLAIN: App = App {
    name: "",
    command: "",
    class: "",
    env: "",
    import: "",
    file: ("", ""),
    pick: (&[], ""),
};
impl App {
    /// The Flatpak it is, if it is one.
    fn flatpak(&self) -> Option<&str> {
        self.command.strip_prefix("flatpak run ")?.split(' ').next()
    }
    /// Why it cannot run here.
    fn missing(&self, s: &Session) -> Fallible<Option<String>> {
        let program = self.command.split(' ').next().unwrap();
        if !program.starts_with('{') && !installed(program) {
            return Ok(Some(format!("{}: no {program}", self.name)));
        }
        let info = |id: &str| s.run("flatpak").args(["info", id]).done();
        let lost = self.flatpak().map(info).transpose()?;
        if lost.is_some_and(|info| info.code != 0) {
            return Ok(Some(format!("{}: not installed", self.name)));
        }
        let import = (!self.import.is_empty()).then(|| needs_python(self.import));
        let lost = import.and_then(Result::err);
        Ok(lost.map(|why| format!("{}: {why}", self.name)))
    }
}

const NEW_WINDOW: &[&str] = &["File", "New Window"];
const MAIN_MENU: &[&str] = &["Main Menu"];
const CHROME: &str = "^(google-chrome-unstable|com\\.google\\.ChromeDev|google-chrome|chrome|Google-chrome-unstable)";
const CODE: &str = "code --user-data-dir={own} --extensions-dir={own}/ext --disable-extensions --new-window --ozone-platform=wayland --disable-gpu --verbose";
const CODE_CLASS: &str = "^(code|Code|code-url-handler)$";
const GLOBAL_MENU: &str = r#"user_pref("widget.gtk.global-menu.enabled", true);
user_pref("widget.gtk.global-menu.wayland.enabled", true);
user_pref("browser.shell.checkDefaultBrowser", false);
"#;
const NATIVE_TITLE: &str = r#"{"window.titleBarStyle": "native", "window.menuBarVisibility": "classic", "workbench.startupEditor": "none"}"#;
const WAYLAND: &str = "GDK_BACKEND=wayland";

/// One small app for each way to have menus.
#[rustfmt::skip]
const KINDS: [App; 5] = [
    // Qt's own dbusmenu, announced to the compositor.
    App { name: "qt6", command: "python3 -I {fixtures}/qt_menubar.py org.mios.AppmenuQt {marker} --tool-window", class: r"^org\.mios\.AppmenuQt$",
        env: "QT_QPA_PLATFORM=wayland", import: QT, pick: (&["View", "Show Grid"], "Show Grid off"), ..PLAIN },
    // A menubar widget, which only accessibility can see.
    App { name: "gtk3", command: "python3 -I {fixtures}/gtk3_menubar.py org.mios.AppmenuGtk3 {marker}", class: r"^org\.mios\.AppmenuGtk3$",
        env: WAYLAND, import: GTK3, pick: (&["File", "Recent", "one.txt"], "one.txt"), ..PLAIN },
    // org.gtk.Menus with stateful actions.
    App { name: "gtk4", command: "python3 -I {fixtures}/gtk4_menus.py org.mios.AppmenuGtk4 {marker}", class: r"^org\.mios\.AppmenuGtk4$",
        env: WAYLAND, import: GTK4, pick: (&["View", "Zoom 200%"], "Zoom 200%"), ..PLAIN },
    // Only a menu button in the header bar.
    App { name: "gtk4-button", command: "python3 -I {fixtures}/gtk4_menus.py org.mios.AppmenuGtk4Burger {marker} --hamburger", class: r"^org\.mios\.AppmenuGtk4Burger$",
        env: WAYLAND, import: GTK4, pick: (MAIN_MENU, "pressed"), ..PLAIN },
    // As Electron and Chromium do it: no menus without the compositor's protocol.
    App { name: "electron", command: "{built}/kde_dbusmenu org.mios.AppmenuElectron {marker}", class: r"^org\.mios\.AppmenuElectron$",
        pick: (&["View", "Full Screen"], "10 Full Screen"), ..PLAIN },
];
/// Real apps with profiles of their own.
#[rustfmt::skip]
const REAL: [App; 17] = [
    App { name: "obs", command: "obs --disable-shutdown-check --disable-updater", class: r"^com\.obsproject\.Studio$",
        env: "XDG_CONFIG_HOME={own} QT_QPA_PLATFORM=wayland", pick: (&["View", "Stats"], "window"), ..PLAIN },
    App { name: "zen", command: "flatpak run app.zen_browser.zen --no-remote --profile {own}", class: r"^app\.zen_browser\.zen$",
        file: ("user.js", GLOBAL_MENU), pick: (NEW_WINDOW, "window"), ..PLAIN },
    App { name: "chrome-dev", command: "flatpak run com.google.ChromeDev --user-data-dir={own} --no-first-run --no-default-browser-check --ozone-platform=wayland", class: CHROME,
        pick: (NEW_WINDOW, "window"), ..PLAIN },
    App { name: "chrome-dev-x11", command: "flatpak run com.google.ChromeDev --user-data-dir={own} --no-first-run --no-default-browser-check --ozone-platform=x11", class: CHROME,
        pick: (NEW_WINDOW, "window"), ..PLAIN },
    App { name: "vscode", command: CODE, class: CODE_CLASS,
        file: ("User/settings.json", r#"{"workbench.startupEditor": "none"}"#), pick: (NEW_WINDOW, "window"), ..PLAIN },
    App { name: "vscode-native", command: CODE, class: CODE_CLASS,
        file: ("User/settings.json", NATIVE_TITLE), pick: (NEW_WINDOW, "window"), ..PLAIN },
    App { name: "virt-manager", command: "flatpak run org.virt_manager.virt-manager --no-fork", class: r"^(org\.virt_manager\.virt-manager|virt-manager)$",
        pick: (&["Help", "About"], "window"), ..PLAIN },
    App { name: "podman-desktop", command: "flatpak run io.podman_desktop.PodmanDesktop", class: "(?i)podman", ..PLAIN },
    App { name: "nautilus", command: "nautilus --new-window {own}", class: r"^org\.gnome\.Nautilus$",
        env: WAYLAND, pick: (MAIN_MENU, "pressed"), ..PLAIN },
    App { name: "ptyxis", command: "ptyxis --new-window", class: r"^org\.gnome\.Ptyxis",
        env: WAYLAND, pick: (MAIN_MENU, "pressed"), ..PLAIN },
    App { name: "ghostty", command: "ghostty", class: r"^com\.mitchellh\.ghostty$", env: WAYLAND, ..PLAIN },
    App { name: "gearlever", command: "flatpak run it.mijorus.gearlever", class: r"^it\.mijorus\.gearlever$",
        pick: (MAIN_MENU, "pressed"), ..PLAIN },
    App { name: "showtime", command: "flatpak run org.gnome.Showtime", class: r"^org\.gnome\.Showtime$", ..PLAIN },
    App { name: "moonlight", command: "flatpak run com.moonlight_stream.Moonlight", class: "(?i)moonlight", ..PLAIN },
    App { name: "blender", command: "flatpak run org.blender.Blender --factory-startup", class: "(?i)blender", ..PLAIN },
    App { name: "alacritty", command: "alacritty", class: "^Alacritty$", ..PLAIN },
    App { name: "wine-notepad", command: "wine notepad", class: "(?i)notepad",
        env: "WINEPREFIX={wine} WINEDEBUG=-all WINEDLLOVERRIDES=mscoree,mshtml=;winemenubuilder.exe=", ..PLAIN },
];
/// All an app gets of the environment: `flatpak run` cannot pass on thousands of MIOS_ settings.
const KEPT: &str = "PATH HOME USER LOGNAME SHELL LANG LC_ALL TERM XDG_DATA_DIRS XDG_CONFIG_DIRS XDG_CURRENT_DESKTOP \
    XDG_SESSION_TYPE XDG_SESSION_DESKTOP XCURSOR_THEME XCURSOR_SIZE XDG_RUNTIME_DIR WAYLAND_DISPLAY \
    DBUS_SESSION_BUS_ADDRESS HYPRLAND_INSTANCE_SIGNATURE";

/// The item at this path of labels, whole or their start, in any case and without the dots at the end.
fn find<'a>(items: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let plain = |label: &str| label.trim_end_matches(['…', '.']).trim().to_lowercase();
    let (wanted, rest) = path.split_first()?;
    let wanted = plain(wanted);
    let label = |one: &Value| plain(one["label"].as_str().unwrap_or_default());
    let items = items.as_array()?;
    let same = items.iter().find(|one| label(one) == wanted);
    let one = same.or_else(|| items.iter().find(|one| label(one).starts_with(&wanted)))?;
    match rest {
        [] => Some(one),
        _ => find(&one["items"], rest).or_else(|| find(&one["submenu"], rest)),
    }
}
/// How many of each kind of item these menus have.
fn counts(exported: &Value) -> Value {
    fn add<'a>(items: &'a Value, all: &mut Vec<&'a Value>) {
        for item in items.as_array().into_iter().flatten() {
            all.push(item);
            add(&item["submenu"], all);
        }
    }
    let menus = exported["menus"].as_array();
    let menus: Vec<&Value> = menus.into_iter().flatten().collect();
    let mut all = Vec::new();
    menus.iter().for_each(|menu| add(&menu["items"], &mut all));
    let given = |one: &Value, key: &str| one[key].as_str().is_some_and(|text| !text.is_empty());
    let count = |holds: &dyn Fn(&Value) -> bool| all.iter().filter(|one| holds(one)).count();
    json!({
        "items": all.len(),
        "disabled": count(&|one| one["enabled"] == false),
        "toggles": count(&|one| given(one, "toggle")),
        "checked": count(&|one| one["checked"] == true),
        "shortcuts": count(&|one| given(one, "shortcut")),
        "submenus": count(&|one| one["submenu"].as_array().is_some_and(|all| !all.is_empty())),
        "buttons": menus.iter().filter(|menu| given(menu, "action")).count(),
    })
}
/// The windows that were not among these.
fn opened_since(s: &Session, old: &[Value]) -> Vec<Value> {
    let mut windows = s.windows();
    windows.retain(|one| !old.iter().any(|old| old["address"] == one["address"]));
    windows
}
fn address(window: &Value) -> &str {
    window["address"].as_str().unwrap_or_default()
}

impl Desk {
    /// What the exporter says of this window once it has menus. The focus is given again if an app takes it away.
    fn menus_of(&self, window: &str, seconds: f64) -> Option<Value> {
        let menus = || {
            let seen = self.exported();
            if seen["address"] != window {
                self.s.focus(window).ok();
                pause(0.4);
            }
            Some(seen).filter(|seen| seen["address"] == window && !labels(seen).is_empty())
        };
        wait(seconds, menus)?;
        // Menus that are filled when they are first read follow.
        pause(1.0);
        Some(self.exported()).filter(|seen| seen["address"] == window && !labels(seen).is_empty())
    }
    /// Opens an app, reads and tries its menus and ends it; tells what was seen.
    fn measure(&mut self, app: &App, built: &Path) -> Fallible<Value> {
        // A sandboxed app sees no other folder than its own.
        let home = Path::new(self.s.host.env.get("HOME").map_or("/", |home| home));
        let folder = match app.flatpak() {
            Some(id) => home.join(".var/app").join(id).join("cache"),
            None => self.s.out.clone(),
        };
        fs::create_dir_all(&folder)?;
        let own = tempfile::Builder::new()
            .prefix("mios-appmenu-test-")
            .tempdir_in(folder)?;
        let marker = own.path().join("marker");
        if !app.file.0.is_empty() {
            write(&own.path().join(app.file.0), app.file.1);
        }
        let (at, fixtures) = (
            own.path().to_string_lossy(),
            "tests/fixtures/appmenu-global",
        );
        let wine = std::env::var("MIOS_LIVE_WINEPREFIX").unwrap_or(format!("{at}/wine"));
        let fill = |text: &str| {
            text.replace("{own}", &at)
                .replace("{marker}", &marker.to_string_lossy())
                .replace("{fixtures}", &repo().join(fixtures).to_string_lossy())
                .replace("{built}", &built.to_string_lossy())
                .replace("{wine}", &wine)
        };
        let words: Vec<String> = app.command.split(' ').map(fill).collect();
        let mut command = self.s.command(&words[0]);
        let kept = |(name, _): &(&String, &String)| KEPT.split(' ').any(|one| one == *name);
        command.env_clear();
        command.envs(self.s.host.env.iter().filter(kept));
        for (name, value) in app.env.split(' ').filter_map(|one| one.split_once('=')) {
            command.env(name, fill(value));
        }
        // The session's own programs get the X server by its number.
        let x11 = self.s.about["x11_display"].as_str();
        if let Some((_, number)) = x11.and_then(|socket| socket.rsplit_once('X')) {
            command.env("DISPLAY", format!(":{number}"));
        }
        // Marks all it starts, in a sandbox too.
        command.env("MIOS_APPMENU_CASE", app.name);
        let all = Swept(format!("MIOS_APPMENU_CASE={}", app.name));

        let old = self.s.windows();
        let class = Regex::new(app.class)?;
        let ours = |s: &Session| {
            let mut windows = opened_since(s, &old);
            windows.retain(|one| class.is_match(one["class"].as_str().unwrap_or_default()));
            windows
        };
        let started = self.s.start(app.name, command.args(&words[1..]))?;
        let opened = wait(45.0, || (!ours(&self.s).is_empty()).then_some(()));
        opened.ok_or_else(|| format!("no window of {}:\n{}", app.name, self.s.log(app.name)))?;
        pause(4.0);
        // A start-up dialog may be beside the main window, which is most likely the largest.
        let is_tool = |one: &Value| {
            let title = one["title"].as_str().unwrap_or_default();
            title.to_lowercase().contains("tool")
        };
        let side = |one: &Value, i: usize| one["size"][i].as_i64().unwrap_or(0);
        let area = |one: &Value| side(one, 0) * side(one, 1);
        let mut windows = ours(&self.s);
        windows.sort_by_key(|one| (is_tool(one), std::cmp::Reverse(area(one))));
        let mut main = windows.first().ok_or("its window is gone")?.clone();
        let mut menus = Value::Null;
        for (window, seconds) in windows.iter().take(4).zip([20.0, 9.0, 9.0, 9.0]) {
            if let Some(found) = self.menus_of(address(window), seconds) {
                (main, menus) = (window.clone(), found);
                break;
            }
        }

        let mut seen = counts(&menus);
        for key in ["class", "title", "xwayland"] {
            seen[key] = main[key].clone();
        }
        seen["app"] = app.name.into();
        seen["windows"] = windows.len().into();
        seen["menus"] = json!(labels(&menus));
        seen["source"] = menus["source"].clone();
        seen["binding"] = menus["binding"].clone();
        let known = self.s.json("mios-appmenu")["menus"].clone();
        seen["compositor"] = named(&known, "address", address(&main));
        if !labels(&menus).is_empty() {
            seen["pick"] = self.pick(app.pick, &main, &menus, &marker)?;
        }
        let tool = ours(&self.s).into_iter();
        let tool = tool.filter(|one| one["address"] != main["address"]);
        if let Some(tool) = tool.clone().find(is_tool) {
            self.s.focus(address(&tool)).ok();
            let ours = || (self.exported()["address"] == tool["address"]).then_some(());
            if wait(10.0, ours).is_some() {
                pause(1.0);
                // Without the focus it stays unknown, which no judgement accepts.
                if let Some(now) =
                    Some(self.exported()).filter(|now| now["address"] == tool["address"])
                {
                    seen["tool_menus"] = json!(labels(&now));
                }
            }
        }
        let keyed = KEYED.contains(&app.name) && !labels(&menus).is_empty();
        if let Some(keyboard) = self.keyboard.as_ref().filter(|_| keyed) {
            seen["keys"] = self.keys(keyboard, address(&main), &menus, &marker)?;
        }
        drop(all);
        // Then its process group: a program may have overwritten its environment.
        self.s.stop(started);
        let left = || ours(&self.s).is_empty();
        until(5.0, &format!("the windows of {} are gone", app.name), left)?;
        Ok(seen)
    }
    /// Activates the item through the exporter and watches for what it does.
    fn pick(
        &self,
        (path, shows): (&[&str], &str),
        window: &Value,
        menus: &Value,
        marker: &Path,
    ) -> Fallible<Value> {
        let Some(item) = find(&menus["menus"], path) else {
            return Ok(json!({"found": path.is_empty()}));
        };
        let target = match &item["action"] {
            Value::Null => &item["id"],
            action => action,
        };
        self.s.focus(address(window)).ok();
        pause(0.3);
        let old = self.s.windows();
        let done = self.activate(menus, target).done()?;
        let shown = || match shows {
            "pressed" => done.code == 0,
            "window" => !opened_since(&self.s, &old).is_empty(),
            text => fs::read_to_string(marker).is_ok_and(|marks| marks.contains(text)),
        };
        let observed = wait(10.0, || shown().then_some(())).is_some();
        let mut seen = json!({"found": true, "told": done.err, "observed": observed});
        if item["toggle"].is_string() {
            pause(1.5);
            let now = self.exported();
            let now = find(&now["menus"], path).map(|item| item["checked"] == true);
            seen["checked"] = json!([item["checked"] == true, now]);
        }
        Ok(seen)
    }
    /// Opens the View menu in the top bar, then goes to its first item and activates it with real keys.
    fn keys(&self, keyboard: &Path, window: &str, menus: &Value, marker: &Path) -> Fallible<Value> {
        let bar = self.bar("bar", &qml("Nested.qml"), ITEMS, true);
        let state = || bar.ask(&self.s, &MENUS);
        let labels = labels(menus);
        let shows = |one: &Value| one["visible"] == true && one["menus"] == json!(labels);
        self.s.focus(window)?;
        once(10.0, "the pills are the app's menus", state, shows)?;
        let view = labels.iter().position(|label| *label == "View");
        let view = view.ok_or("no View menu")?.to_string();
        bar.ask(&self.s, &["appmenu", "openMenu", &view]);
        pause(0.8);
        let (opened, rows) = (state(), bar.ask(&self.s, &["appmenu", "rows"]));
        let marks = || fs::read_to_string(marker).map_or(0, |marks| marks.lines().count());
        let before = marks();
        self.s.run(keyboard).args(["down"]).ok()?;
        pause(0.4);
        let down = state()["cursor"].clone();
        self.s.run(keyboard).args(["enter"]).ok()?;
        let activated = wait(6.0, || (marks() > before).then_some(())).is_some();
        let after = state()["open_menu"].clone();
        bar.ask(&self.s, &["appmenu", "close"]);
        Ok(
            json!({"opened": opened["open_menu"], "rows": rows, "cursor": down,
            "activated": activated, "open_after": after}),
        )
    }
}
/// The apps whose View menu is tried with real keys.
const KEYED: [&str; 3] = ["qt6", "gtk3", "electron"];

/// Each kind of menu arrives whole, with its states, and an activated item reaches the app.
fn judge(kind: &str, seen: &Value) -> Check {
    let (key, from, least): (&str, &str, &[(&str, u64)]) = match kind {
        "qt6" => {
            let least = &[("toggles", 3), ("shortcuts", 2), ("disabled", 1)];
            ("binding", "kde-appmenu", least)
        }
        "gtk3" => {
            let least = &[("toggles", 3), ("checked", 2), ("shortcuts", 2)];
            ("source", "accessibility", least)
        }
        "gtk4" => ("source", "gtk", &[("toggles", 3), ("shortcuts", 1)]),
        "gtk4-button" => ("source", "accessibility", &[("buttons", 1)]),
        _ => {
            let least = &[("toggles", 5), ("shortcuts", 3), ("submenus", 1)];
            ("binding", "kde-appmenu", least)
        }
    };
    let bar = seen["menus"] == json!(["File", "View"]) || kind == "gtk4-button";
    each!(seen;
        &format!("{kind}: the {key} is {from}") => seen[key] == from,
        &format!("{kind}: the menus are File and View") => bar,
        &format!("{kind}: the activated item reaches the app") => seen["pick"]["observed"] == true
    )?;
    for (what, count) in least {
        let enough = seen[what].as_u64() >= Some(*count);
        each!(seen; &format!("{kind}: at least {count} {what}") => enough)?;
    }
    if kind == "qt6" {
        each!(seen;
            "the toggle's new state comes back" => seen["pick"]["checked"][1] == false,
            "its second window without menus gets none" => seen["tool_menus"] == json!([])
        )?;
    }
    if !KEYED.contains(&kind) {
        return Ok(());
    }
    let keys = &seen["keys"];
    let rows = keys["rows"].as_array().into_iter().flatten();
    let some = |key: &str| {
        let mut texts = rows.clone().filter_map(|row| row[key].as_str());
        texts.any(|text| !text.is_empty())
    };
    each!(keys;
        &format!("{kind}: the open menu shows toggles") => some("toggle"),
        &format!("{kind}: the open menu shows shortcuts") => some("shortcut"),
        &format!("{kind}: real keys activate its first item") => keys["activated"] == true,
        &format!("{kind}: that closes the menu") => keys["open_after"] == -1
    )
}
/// The faults that the plugin and the exporter's other sources mend.
fn judge_old(kind: &str, seen: &Value) -> Check {
    let paired = ["bus", "registrar"]
        .iter()
        .any(|how| seen["binding"] == *how);
    let handed = seen["tool_menus"].as_array().map(Vec::is_empty) == Some(false);
    match kind {
        "electron" => each!(seen; "electron: no menus" => seen["menus"] == json!([])),
        "gtk4-button" => Ok(()),
        _ => each!(seen;
            &format!("{kind}: no toggles or shortcuts") => seen["toggles"] == 0 && seen["shortcuts"] == 0,
            "qt6: the bus is searched for its menus" => kind != "qt6" || seen["binding"].is_null() || paired,
            "qt6: its other window has the same menus" => kind != "qt6" || handed
        ),
    }
}

/// The real keyboard and the Electron-like app, built in this folder.
fn built(folder: &Path) -> Fallible<PathBuf> {
    let xml = "appmenu-global/virtual-keyboard-unstable-v1.xml";
    let packages = "wayland-client xkbcommon";
    let keyboard = wayland_program(folder, "appmenu-global/vkbd.c", &[(xml, "vk")], packages)?;
    let shared = run("pkg-config").args(["--variable=pkgdatadir", "wayland-protocols"]);
    let window = format!(
        "{}/stable/xdg-shell/xdg-shell.xml",
        shared.done()?.out.trim()
    );
    needs_path(&window)?;
    let menu = "../../usr/share/mios/hyprland/plugins/mios-appmenu/appmenu.xml";
    let protocols = [(&*window, "xdg-shell"), (menu, "appmenu")];
    let packages = "gio-2.0 gio-unix-2.0 wayland-client";
    let source = "appmenu-global/kde_dbusmenu.c";
    wayland_program(folder, source, &protocols, packages)?;
    Ok(keyboard)
}
fn fixtures_build() -> Check {
    let folder = tempfile::tempdir()?;
    Pointer::build(folder.path())?;
    built(folder.path()).map(|_| ())
}
/// Judges each kind of menu that can be shown here, then skips if there was one that cannot.
fn each_kind(mut desk: Desk, folder: &Path, judge: fn(&str, &Value) -> Check) -> Check {
    let mut missing = Vec::new();
    for kind in &KINDS {
        if let Some(why) = kind.missing(&desk.s)? {
            missing.push(why);
            continue;
        }
        let seen = desk.measure(kind, folder)?;
        println!("{seen}");
        judge(kind.name, &seen)?;
    }
    desk.close()?;
    match missing.is_empty() {
        true => Ok(()),
        false => skip(missing.join("; ")),
    }
}
/// The settings with the plugin under test.
fn plan() -> Fallible<Plan> {
    Host::here()?;
    let path = format!("{:?}", plugin("mios-appmenu")?);
    Ok(Plan::default().set(PLUGIN, "path", &path))
}
/// The session's compositor offers apps the KDE menu protocol.
fn has_protocol(s: &Session) -> bool {
    s.json("mios-appmenu")["version"] == 1
}
fn every_kind_of_menu() -> Check {
    let plan = plan()?;
    let folder = tempfile::tempdir()?;
    let keyboard = built(folder.path())?;
    let mut desk = Desk::open(plan, program("/usr/bin/miosd")?, true)?;
    ensure(has_protocol(&desk.s), "the plugin answers", ())?;
    desk.keyboard = Some(keyboard);
    let bar = desk.bar("bar", &qml("Nested.qml"), ITEMS, true);
    bar.start(&mut desk.s, &MENUS, Value::is_object)?;
    each_kind(desk, folder.path(), judge)
}
fn older_exporter_misses_most() -> Check {
    Host::here()?;
    let old = needs_env(
        "MIOS_MIOSD_OLD",
        "a miosd from before toggles and shortcuts",
    )?;
    needs_path(&old)?;
    let folder = tempfile::tempdir()?;
    built(folder.path())?;
    let plan = Plan::default().set(PLUGIN, "enabled", "false");
    let desk = Desk::open(plan, old.into(), true)?;
    ensure(!has_protocol(&desk.s), "no plugin is loaded", ())?;
    each_kind(desk, folder.path(), judge_old)
}
/// Every real app that is installed opens its window. What it offers changes with its version, so that is only told.
fn real_apps() -> Check {
    let mut desk = Desk::open(plan()?, program("/usr/bin/miosd")?, true)?;
    let x11 = &desk.s.about["x11_display"];
    ensure(x11.is_string(), "the session has an X server", x11)?;
    let wanted = std::env::var("MIOS_APPMENU_CASES").unwrap_or_default();
    let is_wanted = |app: &&App| wanted.is_empty() || wanted.split(',').any(|one| one == app.name);
    let (mut seen, mut failed) = (0, Vec::new());
    for app in REAL.iter().filter(is_wanted) {
        if let Some(why) = app.missing(&desk.s)? {
            println!("{why}");
            continue;
        }
        seen += 1;
        match desk.measure(app, Path::new("")) {
            Ok(told) => println!("{told}"),
            Err(why) => failed.push(why.to_string()),
        }
    }
    desk.close()?;
    ensure(failed.is_empty(), "every app opens and ends", &failed)?;
    match seen {
        0 => skip("needs one of the real apps"),
        _ => Ok(()),
    }
}

/// What a machine once measured, in short.
fn measured(kind: &str) -> Value {
    let keys = json!({"rows": [{"toggle": "", "shortcut": ""}, {"toggle": "check", "shortcut": "Ctrl+G"}],
        "activated": true, "open_after": -1});
    let (key, from) = match kind {
        "gtk3" | "gtk4-button" => ("source", "accessibility"),
        "gtk4" => ("source", "gtk"),
        _ => ("binding", "kde-appmenu"),
    };
    let mut seen = json!({"menus": ["File", "View"], "toggles": 5, "checked": 2, "shortcuts": 3, "disabled": 1,
        "submenus": 1, "buttons": 1, "pick": {"observed": true, "checked": [true, false]},
        "tool_menus": [], "keys": keys});
    seen[key] = from.into();
    seen
}
fn judged_right() -> Check {
    let menus = json!([
        {"label": "File", "items": [
            {"id": "1", "label": "Open Recent", "submenu": [{"label": "one.txt", "id": "2"}]},
            {"id": "3", "label": "Open…", "shortcut": "Ctrl+O", "submenu": []},
            {"id": "4", "label": "Off", "enabled": false, "toggle": ""}]},
        {"label": "Main Menu", "action": "press", "items": [
            {"id": "5", "label": "Grid", "enabled": true, "toggle": "check", "checked": true}]},
    ]);
    for (path, id) in [
        (&["file", "Open"][..], Some("3")),
        (&["File", "open r", "one.txt"], Some("2")),
        (&["File", "one.txt"], None),
        (&["Edit"], None),
        (&[], None),
    ] {
        let found = find(&menus, path).and_then(|one| one["id"].as_str());
        assert_eq!(found, id, "{path:?}");
    }
    let exported = json!({"menus": menus});
    let all = json!({"items": 5, "disabled": 1, "toggles": 1, "checked": 1, "shortcuts": 1, "submenus": 1, "buttons": 1});
    assert_eq!(counts(&exported), all);
    assert_eq!(labels(&exported), ["File", "Main Menu"]);
    assert!(labels(&Value::Null).is_empty() && counts(&Value::Null)["items"] == 0);

    let outputs = r#"{"outputs": {"A": {"mobile": true, "x": 1}, "B": {"mobile": false}}}"#;
    let (all, phone) = as_desktop(outputs);
    assert!(phone && all["outputs"]["A"] == json!({"mobile": false, "x": 1}));
    assert!(!as_desktop(&all.to_string()).1 && as_desktop("").0["version"] == 1);

    for kind in KINDS.map(|kind| kind.name) {
        judge(kind, &measured(kind))?;
        assert!(judge(kind, &json!({})).is_err(), "{kind} without a window");
    }
    for (kind, at, value) in [
        ("qt6", "/binding", json!("bus")),
        ("gtk3", "/source", json!("gtk")),
        ("electron", "/binding", Value::Null),
        ("gtk4", "/menus", json!(["View"])),
        ("gtk4-button", "/pick/observed", json!(false)),
        ("qt6", "/toggles", json!(2)),
        ("qt6", "/shortcuts", json!(1)),
        ("qt6", "/disabled", json!(0)),
        ("gtk3", "/toggles", json!(2)),
        ("gtk3", "/checked", json!(1)),
        ("gtk3", "/shortcuts", json!(1)),
        ("gtk4", "/toggles", json!(2)),
        ("gtk4", "/shortcuts", json!(0)),
        ("gtk4-button", "/buttons", json!(0)),
        ("electron", "/toggles", json!(4)),
        ("electron", "/shortcuts", json!(2)),
        ("electron", "/submenus", json!(0)),
        ("qt6", "/pick/checked/1", json!(true)),
        ("qt6", "/tool_menus", json!(["File", "View"])),
        ("qt6", "/tool_menus", Value::Null),
        ("gtk3", "/keys", Value::Null),
        ("gtk3", "/keys/rows/1/toggle", json!("")),
        ("electron", "/keys/rows/1/shortcut", json!("")),
        ("electron", "/keys/activated", json!(false)),
        ("qt6", "/keys/open_after", json!(1)),
    ] {
        let mut seen = measured(kind);
        *seen.pointer_mut(at).unwrap() = value;
        assert!(judge(kind, &seen).is_err(), "{kind} with {seen}");
    }

    let old = json!({"menus": ["File", "View"], "toggles": 0, "shortcuts": 0, "binding": "bus", "tool_menus": ["File", "View"]});
    judge_old("qt6", &old)?;
    judge_old("gtk3", &old)?;
    judge_old("electron", &json!({"menus": []}))?;
    assert!(judge_old("electron", &old).is_err());
    for (at, value) in [
        ("toggles", json!(1)),
        ("shortcuts", json!(1)),
        ("binding", json!("kde-appmenu")),
        ("tool_menus", json!([])),
        ("tool_menus", Value::Null),
    ] {
        let mut seen = old.clone();
        seen[at] = value;
        assert!(judge_old("qt6", &seen).is_err(), "{seen}");
    }
    Ok(())
}

// Stand-ins for a desktop with one app: its menubar window is 0x7 and its tool window 0x8.

const HYPRCTL: &str = r#"#!/bin/sh
cd "$XDG_RUNTIME_DIR"
case "$*" in
*instances*) echo '[{"instance":"outer","pid":7}]' ;;
*monitors*) echo '[{"name":"A","width":300,"height":200,"scale":2.0}]' ;;
*clients) cat windows 2>/dev/null || echo '[{"address":"0x5","class":"mios-nested-terminal"}]' ;;
*focus*0x7*) echo 0x7 > active ;;
*focus*0x8*) echo 0x8 > active ;;
*activewindow) echo "{\"address\":\"$(cat active)\"}" ;;
esac"#;
const MIOSD: &str = r#"#!/bin/sh
cd "$XDG_RUNTIME_DIR"
if [ "$2" = activate ]; then
    [ "$*" = "appmenu activate rehearsed grid --window 0x7" ] || { echo "asked for $*" >&2; exit 1; }
    echo "Show Grid off" >> "$(cat marker)"; echo false > grid; exit
fi
mkdir mios; echo true > grid
while sleep 0.1; do
    menus=
    [ "$(cat active)" = 0x7 ] && menus='{"label":"File","items":[{"label":"Open…","shortcut":"Ctrl+O"},{"label":"Off","enabled":false}]},
        {"label":"View","items":[{"label":"Show Grid","id":"grid","toggle":"check","shortcut":"Ctrl+G","checked":'$(cat grid)'},
        {"label":"Zoom 100%","toggle":"radio"},{"label":"Zoom 200%","toggle":"radio"}]}'
    echo "{\"app_id\":\"rehearsed\",\"address\":\"$(cat active)\",\"binding\":\"kde-appmenu\",\"menus\":[$menus]}" > mios/new
    mv mios/new mios/appmenu.json
done"#;
const REHEARSED: &str = r#"#!/bin/sh
cd "$XDG_RUNTIME_DIR"
echo "$1" > marker; env > env; setsid sleep 300 &
env -i sleep 300 & echo $! > unmarked
trap 'rm windows; exit' TERM
echo '[{"address":"0x8","class":"rehearsed","title":"Tool window","size":[9,9]},
    {"address":"0x7","class":"rehearsed","title":"Main","size":[3,3]}]' > windows
sleep 300 & wait"#;
const QUICKSHELL: &str = r#"#!/bin/sh
cd "$XDG_RUNTIME_DIR"
[ "$1" = ipc ] || { sleep 300 & wait; exit; }
case "$6 $7" in
"appmenu state") echo "{\"visible\":true,\"menus\":[\"File\",\"View\"],\"open_menu\":$(cat open || echo -1),\"cursor\":0}" ;;
"appmenu openMenu") echo "$8" > open ;;
"appmenu rows") echo '[{"label":"Show Grid","toggle":"check","shortcut":"Ctrl+G"}]' ;;
"appmenu close") echo -1 > open ;;
esac"#;
const KEYBOARD: &str = r#"#!/bin/sh
cd "$XDG_RUNTIME_DIR"
[ "$1 $(cat open)" = "enter 1" ] && { echo "Show Grid on" >> "$(cat marker)"; echo -1 > open; }
exit 0"#;
/// An app is opened, read, tried and ended, and nothing else is.
fn rehearsal() -> Check {
    needs(&["dbus-daemon", "setsid"])?;
    let folder = tempfile::tempdir()?;
    let (dir, bin) = (folder.path(), folder.path().join("bin"));
    let programs = [
        ("hyprctl", HYPRCTL),
        ("bwrap", BWRAP),
        ("quickshell", QUICKSHELL),
        ("rehearsed", REHEARSED),
    ];
    let host = stand_in_desktop(dir, &programs)?;
    let quickshell = bin.join("quickshell").display().to_string();
    let mut s = Session::begin(host, Plan::default(), None)?;
    Shell::new("own", &quickshell, "own.qml").launch(&mut s)?;
    let mut desk = Desk::begin(s, stand_in(&bin, "miosd", MIOSD), quickshell)?;
    desk.export()?;
    desk.keyboard = Some(stand_in(&bin, "vkbd", KEYBOARD));
    let mut other = desk.s.command("sleep");
    let other = other.arg("300").env("MIOS_APPMENU_CASE", "qt6-too");
    let other = desk.s.start("other", other)?;

    let app = App {
        command: "rehearsed {marker}",
        class: "^rehearsed$",
        env: "LOOK={own}",
        import: "",
        ..KINDS[0]
    };
    let seen = desk.measure(&app, dir)?;
    judge("qt6", &seen)?;
    assert_eq!(
        [&seen["title"], &seen["windows"]],
        [&json!("Main"), &json!(2)]
    );
    assert_eq!(seen["pick"]["checked"], json!([true, false]));
    assert!(processes("MIOS_APPMENU_CASE=qt6").is_empty() && running(other));
    let unmarked = fs::read_to_string(desk.s.runtime.join("unmarked"))?;
    let unmarked = unmarked.trim().parse()?;
    until(2.0, "its group has ended too", || !running(unmarked))?;
    let env = fs::read_to_string(desk.s.runtime.join("env"))?;
    has(
        &env,
        &["LOOK=/", "MIOS_APPMENU_CASE=qt6\n", "WAYLAND_DISPLAY=wl-9"],
    )?;
    lacks(&env, &["MIOS_VENDOR_TOML"])?;
    let own = env.lines().find_map(|line| line.strip_prefix("LOOK="));
    assert!(!Path::new(own.unwrap()).exists(), "its folder is gone");

    let bus = desk.on_bus.0.clone();
    assert!(!processes(&bus).is_empty());
    desk.close()?;
    assert!(processes(&bus).is_empty() && !running(other));
    Ok(())
}

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("every kind of app menu is judged right", judged_right),
    ("an app under test is opened, tried and ended with all it started", rehearsal),
    ("the menu apps, the pointer and the keyboard build", fixtures_build),
    ("an app's menus are pills that a real pointer opens", menus_show_as_pills),
    ("a shell from before app menus shows none", older_shell_has_no_menus),
    ("every kind of app menu reaches the top bar whole", every_kind_of_menu),
    ("an older exporter misses toggles, shortcuts and whole menus", older_exporter_misses_most),
    ("real apps open and tell their menus", real_apps),
];
