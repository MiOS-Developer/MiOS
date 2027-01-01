// AI-hint: Live tests of what the on-screen keyboard relies on: Qt, GTK, Chrome, XWayland and terminal fields say that they have the focus, the focus reporter follows them and the input method turns on. Their bus and accessibility bus are private to the session.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, src/mios-rs/mios-runtime/src/port/mios_osk_focus.rs, tools/native/mios-inputd/src/osk.rs, tests/fixtures/osk-qa-matrix/qt_fields.qml
//! Only roles, states and the names of applications are read, never what a field holds.
use super::*;
use std::{
    io::Write,
    os::unix::fs::{FileTypeExt, MetadataExt},
};
use zbus::{
    blocking::{connection::Builder, fdo::DBusProxy, Connection},
    zvariant::{DynamicDeserialize, OwnedObjectPath, OwnedValue, Value as Variant},
};

const FIELDS: &str = "tests/fixtures/osk-qa-matrix";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const LAUNCHER: &str = "/usr/libexec/at-spi-bus-launcher";
const REGISTRAR: &str = "/usr/libexec/at-spi2-registryd";
const INPUTD: &str = "/usr/libexec/mios/mios-inputd";
const CHROME: &str = "com.google.ChromeDev";
// Accessibility roles and states, by their numbers on the bus.
const FRAME: u32 = 23;
const PASSWORD: u32 = 40;
const TERMINAL: u32 = 60;
/// Dialog, frame, window.
const FRAMES: &[u32] = &[16, FRAME, 69];
const ACTIVE: u32 = 1;
const EDITABLE: u32 = 7;
const FOCUSED: u32 = 12;

fn me() -> u32 {
    fs::metadata("/proc/self").unwrap().uid()
}
/// The session's runtime folder, unless it is the desktop's own or others can use it.
fn private_folder(folder: &Path, desktop: &Path) -> Fallible<PathBuf> {
    let (real, desktop) = (folder.canonicalize()?, desktop.canonicalize()?);
    let about = fs::metadata(&real)?;
    let name = real.file_name().unwrap_or_default().to_string_lossy();
    let ours = real.parent() == Some(&desktop) && name.starts_with("mios-nested-desktop-");
    let closed = about.is_dir() && about.uid() == me() && about.mode() & 0o7777 == 0o700;
    ensure(ours && closed, "a private runtime folder", &real)?;
    Ok(real)
}
/// Refuses every bus address but one socket of ours in the session's own folder.
fn private_bus(address: &str, runtime: &Path) -> Check {
    let path = address.strip_prefix("unix:path=").unwrap_or_default();
    let path = Path::new(path.split(',').next().unwrap());
    let one = !address.contains([';', '%']) && path.is_absolute();
    ensure(one, "a bus with one plain socket path", address)?;
    let folder = path.parent().ok_or("no folder")?.canonicalize()?;
    let inside = folder == runtime || folder == runtime.join("at-spi");
    let about = fs::symlink_metadata(path)?;
    let ours = about.file_type().is_socket() && about.uid() == me();
    ensure(inside && ours, "a socket of the session", address)
}
/// Takes away every way to the person's own session, and sends settings and caches into the session's folder.
fn private_env(env: &mut HashMap<String, String>, runtime: &Path) {
    for unwanted in "DISPLAY XAUTHORITY DBUS_SESSION_BUS_ADDRESS DBUS_SESSION_BUS_PID DBUS_STARTER_ADDRESS \
        DBUS_STARTER_BUS_TYPE AT_SPI_BUS_ADDRESS SESSION_MANAGER DESKTOP_AUTOSTART_ID XDG_SESSION_ID"
        .split_whitespace()
    {
        env.remove(unwanted);
    }
    let own = |name: &str| runtime.join("osk").join(name).display().to_string();
    for (name, value) in [
        ("XDG_RUNTIME_DIR", runtime.display().to_string()),
        ("HOME", own("home")),
        ("XDG_CONFIG_HOME", own("config")),
        ("XDG_CACHE_HOME", own("cache")),
        ("XDG_DATA_HOME", own("data")),
        ("XDG_STATE_HOME", own("state")),
        ("GSETTINGS_BACKEND", "memory".into()),
        // The other one, dbus-broker, needs a systemd user session.
        ("ATSPI_DBUS_IMPLEMENTATION", "dbus-daemon".into()),
        ("NO_AT_BRIDGE", "0".into()),
        ("GTK_A11Y", "atspi".into()),
        ("QT_ACCESSIBILITY", "1".into()),
        ("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1".into()),
        ("QT_QPA_PLATFORM", "wayland".into()),
    ] {
        env.insert(name.into(), value);
    }
}
/// The accessibility sockets of a desktop. One that is made anew has another inode or time.
fn sockets(desktop: &Path) -> Vec<(PathBuf, u64, i64, i64)> {
    let files = fs::read_dir(desktop.join("at-spi")).into_iter().flatten();
    let seen = files.flatten().filter_map(|file| {
        let about = file.metadata().ok()?;
        let made = (about.ino(), about.ctime(), about.ctime_nsec());
        let socket = about.file_type().is_socket();
        socket.then(|| (file.path(), made.0, made.1, made.2))
    });
    let mut seen: Vec<_> = seen.collect();
    seen.sort();
    seen
}
/// The programs that have this runtime folder.
fn inside(runtime: &Path) -> Vec<u32> {
    let mark = format!("XDG_RUNTIME_DIR={}", runtime.display());
    let has_it = |pid: &u32| {
        let env = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        env.split(|byte| *byte == 0)
            .any(|one| one == mark.as_bytes())
    };
    let all = fs::read_dir("/proc").unwrap().flatten();
    let pids = all.filter_map(|one| one.file_name().to_str()?.parse().ok());
    pids.filter(has_it).collect()
}
/// Ends the programs of a runtime folder, also those a sandbox or a bus started, but not the spared ones.
fn sweep(runtime: &Path, spared: &[u32]) -> Check {
    let mut left = inside(runtime);
    left.retain(|pid| !spared.contains(pid));
    let gone = || !left.iter().any(|pid| running(*pid));
    for name in ["TERM", "KILL"] {
        left.iter()
            .filter(|pid| running(**pid))
            .for_each(|pid| signal(*pid, name));
        if until(2.0, "they ended", gone).is_ok() {
            return Ok(());
        }
    }
    ensure(false, "every program of the case ended", &left)
}

/// An object on the accessibility bus: its application's bus name and its path.
type Node = (String, OwnedObjectPath);
fn node(name: &str, path: &str) -> Node {
    (name.into(), path.to_string().try_into().unwrap())
}
/// An application: a part of its name, or the process that owns its window.
type App<'a> = (&'a str, u32);
/// What an application says about one of its parts.
#[derive(Debug)]
struct Part {
    role: u32,
    active: bool,
    editable: bool,
    focused: bool,
    at: Node,
}
/// The accessibility bus.
struct Access(Connection);
impl Access {
    fn connect(address: &str) -> Fallible<Access> {
        let bus = Builder::address(address)?.method_timeout(Duration::from_secs(1));
        Ok(Access(bus.build()?))
    }
    fn ask<R>(&self, at: &Node, interface: &str, method: &str) -> Fallible<R>
    where
        R: for<'a> DynamicDeserialize<'a>,
    {
        let to = Some(at.0.as_str());
        let answer = self
            .0
            .call_method(to, &at.1, Some(interface), method, &())?;
        Ok(answer.body().deserialize()?)
    }
    /// Every application with its name and process.
    fn apps(&self) -> Fallible<Vec<(Node, String, u32)>> {
        let all: Vec<Node> = self.ask(&node(REGISTRY, ROOT), ACCESSIBLE, "GetChildren")?;
        let about = |app: Node| -> Fallible<_> {
            let (to, name) = (Some(app.0.as_str()), (ACCESSIBLE, "Name"));
            let name = self
                .0
                .call_method(to, &app.1, Some(PROPERTIES), "Get", &name)?;
            let name: OwnedValue = name.body().deserialize()?;
            let owner = app.0.as_str().try_into()?;
            let pid = DBusProxy::new(&self.0)?.get_connection_unix_process_id(owner)?;
            Ok((app, name.try_into()?, pid))
        };
        // An application may end meanwhile.
        Ok(all.into_iter().filter_map(|app| about(app).ok()).collect())
    }
    /// The parts of an application that a check may ask about, from the top down.
    fn parts(&self, (name, pid): App) -> Fallible<Vec<Part>> {
        let (apps, name) = (self.apps()?, name.to_lowercase());
        let this =
            |app: &&(Node, String, u32)| app.1.to_lowercase().contains(&name) || app.2 == pid;
        let app = apps.iter().find(this);
        let app = app.ok_or_else(|| format!("no {name} ({pid}) among {apps:?}"))?;
        let mut found = Vec::new();
        self.walk(&app.0, 0, &mut found);
        Ok(found)
    }
    fn walk(&self, at: &Node, depth: usize, found: &mut Vec<Part>) {
        let role = self.ask::<u32>(at, ACCESSIBLE, "GetRole");
        let states = self.ask::<Vec<u32>>(at, ACCESSIBLE, "GetState");
        let (Ok(role), Ok(states)) = (role, states) else {
            return;
        };
        let is = |state: u32| states.first().is_some_and(|word| word & 1 << state != 0);
        let (active, editable, focused) = (is(ACTIVE), is(EDITABLE), is(FOCUSED));
        if active || editable || focused || [PASSWORD, TERMINAL].contains(&role) {
            let at = at.clone();
            found.push(Part {
                role,
                active,
                editable,
                focused,
                at,
            });
        }
        let children = self.ask::<Vec<Node>>(at, ACCESSIBLE, "GetChildren");
        if depth < 12 {
            let children = children.unwrap_or_default();
            children
                .iter()
                .take(60)
                .for_each(|child| self.walk(child, depth + 1, found));
        }
    }
    /// Waits for a part like this.
    fn part(
        &self,
        app: App,
        seconds: f64,
        what: &str,
        like: impl Fn(&Part) -> bool,
    ) -> Fallible<Part> {
        let found = wait(seconds, || self.parts(app).ok()?.into_iter().find(&like));
        let seen = || format!("{} has no {what}; seen: {:?}", app.0, self.parts(app));
        found.ok_or_else(|| seen().into())
    }
    /// The text field has the focus and, if roles are given, a window of such a role is the active one.
    fn focused(&self, app: App, seconds: f64, frames: &[u32]) -> Check {
        self.part(app, seconds, "editable field", |part| part.editable)?;
        self.part(app, 3.0, "focused editable field", |part| {
            part.focused && part.editable
        })?;
        if !frames.is_empty() {
            let active = |part: &Part| part.active && frames.contains(&part.role);
            self.part(app, 3.0, "active window", active)?;
        }
        Ok(())
    }
    /// Gives the first text field, or the first password field, the focus.
    fn grab(&self, app: App, password: bool) -> Check {
        let field = |part: &Part| part.editable && (part.role == PASSWORD) == password;
        let what = if password {
            "password field"
        } else {
            "text field"
        };
        let one = self.part(app, 3.0, what, field)?;
        let taken: bool = self.ask(&one.at, COMPONENT, "GrabFocus")?;
        ensure(taken, "the field takes the focus", &one)?;
        let focused = |part: &Part| field(part) && part.focused;
        self.part(app, 3.0, &format!("focused {what}"), focused)
            .map(drop)
    }
}

/// What the focus reporter wrote: the window of the focused field, or nothing, and whether the field is secret.
fn reports(log: &str) -> Fallible<Vec<(String, bool)>> {
    let read = |line: &str| -> Fallible<(String, bool)> {
        let row: Value = serde_json::from_str(line).map_err(|e| format!("{e}: {line}"))?;
        let mut keys: Vec<&String> = row.as_object().ok_or("no object")?.keys().collect();
        keys.sort_unstable();
        ensure(
            keys == ["address", "generation", "sensitive"],
            "only these keys",
            &keys,
        )?;
        let address = row["address"].as_str().ok_or("no address")?;
        Ok((
            address.into(),
            row["sensitive"].as_bool().ok_or("not a truth value")?,
        ))
    };
    log.lines()
        .filter(|line| !line.trim().is_empty())
        .map(read)
        .collect()
}
/// The states that the input method told, oldest first; it says other things too.
fn states(log: &str) -> Vec<Value> {
    let rows = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok());
    rows.filter(|row| row["type"] == "state").collect()
}
/// Whether the input method ever said that this is so.
fn stated(log: &str, key: &str) -> bool {
    states(log).iter().any(|state| state[key] == true)
}

/// A session with a bus and an accessibility bus of its own.
struct Desk {
    session: Session,
    access: Access,
}
/// A window with fields.
struct Form {
    program: u32,
    address: String,
    app: (&'static str, u32),
}
/// Gives the programs of a session a bus and an accessibility bus of their own; gives the latter.
fn private_buses(session: &mut Session, runtime: &Path) -> Fallible<Access> {
    private_env(&mut session.host.env, runtime);
    fs::create_dir_all(&session.host.env["HOME"])?;
    let address = format!("unix:path={}/session-bus", runtime.display());
    let mut bus = session.command("dbus-daemon");
    bus.args(["--session", "--nofork", "--nopidfile"]);
    session.start("bus", bus.arg(format!("--address={address}")))?;
    let there = || private_bus(&address, runtime).and_then(|()| Access::connect(&address));
    let bus = wait(4.0, || there().ok()).ok_or("no private session bus")?;
    let env = &mut session.host.env;
    env.insert("DBUS_SESSION_BUS_ADDRESS".into(), address);

    let mut launcher = session.command(LAUNCHER);
    session.start("accessibility", launcher.arg("--launch-immediately"))?;
    let service = node("org.a11y.Bus", "/org/a11y/bus");
    let told = || bus.ask::<String>(&service, "org.a11y.Bus", "GetAddress");
    let address = wait(4.0, || told().ok()).ok_or("no accessibility bus")?;
    private_bus(&address, runtime)?;
    let access = wait(4.0, || Access::connect(&address).ok());
    let access = access.ok_or("the accessibility bus does not answer")?;
    let env = &mut session.host.env;
    env.insert("AT_SPI_BUS_ADDRESS".into(), address);
    let mut registrar = session.command(REGISTRAR);
    session.start("registry", &mut registrar)?;
    let on = ("org.a11y.Status", "IsEnabled", Variant::from(true));
    let (to, path) = (Some(service.0.as_str()), &service.1);
    bus.0.call_method(to, path, Some(PROPERTIES), "Set", &on)?;
    Ok(access)
}
impl Desk {
    /// Runs a check in a new session, then ends it. The person's own accessibility bus must be as it was.
    fn with(check: impl FnOnce(&mut Desk) -> Check) -> Check {
        let desktop = PathBuf::from(&Host::here()?.env["XDG_RUNTIME_DIR"]);
        needs(&["dbus-daemon"])?;
        needs_path(LAUNCHER)?;
        needs_path(REGISTRAR)?;
        let before = sockets(&desktop);
        let same = || {
            ensure(
                sockets(&desktop) == before,
                "the desktop's own accessibility bus is untouched",
                &before,
            )
        };
        // The shell's own keyboard would hold the seat's only input method.
        let plan = Plan::default().set("desktop.dock.osk", "enabled", "false");
        let mut session = plan.open()?;
        let runtime = private_folder(&session.runtime, &desktop)?;
        // The programs of the session itself.
        let spared = inside(&runtime);
        let access = private_buses(&mut session, &runtime);
        let (session, done) = match access {
            Ok(access) => {
                let mut desk = Desk { session, access };
                let done = same().and_then(|()| check(&mut desk));
                (desk.session, done)
            }
            Err(why) => (session, Err(why)),
        };
        let swept = sweep(&runtime, &spared);
        let closed = session.close();
        done.and(swept).and(closed).and(same())
    }
    /// Starts a program, waits for its window and gives it the keyboard.
    fn show(
        &mut self,
        title: &str,
        app: &'static str,
        seconds: f64,
        x11: bool,
        command: &mut Command,
    ) -> Fallible<Form> {
        let program = self.session.start(title, command)?;
        let mapped = || {
            self.session
                .window(title)
                .filter(|one| one["xwayland"] == x11)
        };
        let window = wait(seconds, mapped);
        let window = window.ok_or_else(|| {
            let (log, seen) = (self.session.log(title), self.session.windows());
            format!("no window {title} (XWayland: {x11}) in {seconds} s: {log}\nseen: {seen:?}")
        })?;
        let address = window["address"].as_str().ok_or("no address")?.to_string();
        self.session.focus(&address)?;
        let pid = window["pid"].as_u64().ok_or("no process")? as u32;
        Ok(Form {
            program,
            address,
            app: (app, pid),
        })
    }
    /// Shows the fields of a toolkit.
    fn form(&mut self, toolkit: &str) -> Fallible<Form> {
        let (program, file, title, app) = match toolkit {
            "Qt" => (QML, "qt_fields.qml", "mios-osk-qa-qt", "Qml"),
            "GTK 4" => (
                framerate::python()?,
                "gtk4_fields.py",
                "mios-osk-qa-gtk4",
                "python3",
            ),
            _ => (
                framerate::python()?,
                "gtk3_fields.py",
                "mios-osk-qa-gtk3",
                "gtk3_fields",
            ),
        };
        let mut command = self.session.command(program);
        command.arg(repo().join(FIELDS).join(file));
        let x11 = toolkit == "GTK 3 on XWayland";
        if x11 {
            let display = self.session.about["x11_display"]
                .as_str()
                .unwrap_or_default();
            let own = display.contains(&*self.session.runtime.to_string_lossy());
            ensure(own, "the session has an X11 display of its own", display)?;
            command
                .env("GDK_BACKEND", "x11")
                .env("DISPLAY", display)
                .env("WAYLAND_DISPLAY", "");
        } else if toolkit == "GTK 3" {
            command.env("GDK_BACKEND", "wayland");
        }
        self.show(title, app, 6.0, x11, &mut command)
    }
    /// Starts the input method and waits until it has the seat. It ends with its input, which stays open until it is stopped.
    fn input_method(&mut self, name: &str) -> Fallible<u32> {
        let mut serve = self.session.command(program(INPUTD)?);
        serve.args(["osk", "serve"]).stdin(Stdio::piped());
        let serve = self.session.start(name, &mut serve)?;
        self.says(name, 4.0, "available")?;
        Ok(serve)
    }
    fn says(&self, name: &str, seconds: f64, key: &str) -> Check {
        let log = || self.session.log(name);
        until(seconds, &format!("{name}: {key}"), || stated(&log(), key))
            .map_err(|e| format!("{e}\n{}", log()).into())
    }
    /// Gives the input method a text to type.
    fn commit(&mut self, serve: u32, text: &str) -> Check {
        let mut started = self.session.started.iter_mut();
        let serve = started.find(|child| child.id() == serve);
        let input = serve.and_then(|child| child.stdin.as_mut());
        let input = input.ok_or("the input method is gone")?;
        Ok(writeln!(input, "{}", json!({ "commit": text }))?)
    }
    /// Waits until the reporter's last word is this window, and whether its field is secret.
    fn reported(&self, form: &Form, sensitive: bool) -> Check {
        let rows = || reports(&self.session.log("reporter"));
        let wanted = (form.address.clone(), sensitive);
        wait(2.0, || (rows().ok()?.last() == Some(&wanted)).then_some(()));
        let rows = rows()?;
        ensure(
            rows.last() == Some(&wanted),
            &format!("the reporter says {wanted:?}"),
            &rows,
        )
    }
    /// The reporter names a field that had the focus before it started, then follows the focus to a password and back.
    fn follows(&mut self, form: &Form) -> Check {
        let mut reporter = self.session.command(program("/usr/bin/miosd")?);
        reporter.args(["run", "mios-osk-focus.py"]);
        let reporter = self.session.start("reporter", &mut reporter)?;
        self.reported(form, false)?;
        for password in [true, false] {
            self.access.grab(form.app, password)?;
            self.reported(form, password)?;
        }
        self.session.stop(reporter);
        Ok(())
    }
}

/// An application with a text and a password field that notes which names and texts are read.
struct Thing(&'static str, std::sync::Arc<Mutex<(String, Vec<String>)>>);
#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Thing {
    fn get_role(&self) -> u32 {
        match self.0 {
            "/app/password" => PASSWORD,
            "/app" => FRAME,
            _ => 79,
        }
    }
    fn get_state(&self) -> Vec<u32> {
        let focused = u32::from(self.1.lock().unwrap().0 == self.0) << FOCUSED;
        vec![
            if self.0 == "/app" {
                1 << ACTIVE
            } else {
                1 << EDITABLE | focused
            },
            0,
        ]
    }
    fn get_children(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> Vec<Node> {
        let me = header.destination().unwrap();
        let children: &[&str] = match self.0 {
            ROOT => &["/gone", "/app"],
            "/app" => &["/app/gone", "/app/text", "/app/password"],
            _ => &[],
        };
        children.iter().map(|path| node(me, path)).collect()
    }
    #[zbus(property)]
    fn name(&self) -> String {
        self.1.lock().unwrap().1.push(format!("name of {}", self.0));
        "Stand-in".into()
    }
}
struct Field(Thing);
#[zbus::interface(name = "org.a11y.atspi.Component")]
impl Field {
    fn grab_focus(&self) -> bool {
        let Thing(path, seen) = &self.0;
        seen.lock().unwrap().0 = path.to_string();
        true
    }
}
struct Secret(Thing);
#[zbus::interface(name = "org.a11y.atspi.Text")]
impl Secret {
    fn get_text(&self, _from: i32, _to: i32) -> String {
        self.0 .1.lock().unwrap().1.push("a text".into());
        "secret".into()
    }
}

pub const CASES: &[Case] = &[
    ("a Qt field reports the focus, and the reporter follows it to a password and back", || {
        needs_path(QML)?;
        Desk::with(|desk| {
            let form = desk.form("Qt")?;
            desk.access.focused(form.app, 5.0, &[FRAME])?;
            desk.follows(&form)
        })
    }),
    ("a GTK 3 field reports the focus, and the reporter follows it to a password and back", || {
        framerate::python()?;
        Desk::with(|desk| {
            let form = desk.form("GTK 3")?;
            desk.access.focused(form.app, 5.0, FRAMES)?;
            desk.follows(&form)
        })
    }),
    ("GTK 4 fields and GTK 3 fields on XWayland report the focus", || {
        framerate::python()?;
        Desk::with(|desk| {
            for toolkit in ["GTK 4", "GTK 3 on XWayland"] {
                let form = desk.form(toolkit)?;
                desk.access.focused(form.app, 5.0, FRAMES)?;
                desk.session.stop(form.program);
            }
            Ok(())
        })
    }),
    ("the input method turns on for Qt and GTK 3 fields", || {
        needs_path(QML)?;
        framerate::python()?;
        program(INPUTD)?;
        Desk::with(|desk| {
            for (toolkit, seconds) in [("Qt", 4.0), ("GTK 3", 6.0)] {
                let name = format!("input method, {toolkit}");
                let serve = desk.input_method(&name)?;
                let form = desk.form(toolkit)?;
                desk.says(&name, seconds, "active")?;
                desk.session.stop(form.program);
                desk.session.stop(serve);
            }
            Ok(())
        })
    }),
    ("a field in Chrome reports the focus, and takes typed words until a password field has it", || {
        let host = Host::here()?;
        needs(&["flatpak"])?;
        program(INPUTD)?;
        if !host.command("flatpak").args(["info", CHROME]).output()?.status.success() {
            return skip(format!("needs the flatpak {CHROME}"));
        }
        Desk::with(|desk| {
            let runtime = desk.session.runtime.display().to_string();
            let fields = repo().join(FIELDS).canonicalize()?.display().to_string();
            let profile = format!("{runtime}/chrome-profile");
            fs::create_dir(&profile)?;
            let serve = desk.input_method("input method")?;
            let mut chrome = desk.session.command("flatpak");
            chrome.args([
                "run",
                &format!("--filesystem={runtime}"),
                &format!("--filesystem={fields}"),
                "--socket=wayland",
                "--share=ipc",
                &format!("--env=WAYLAND_DISPLAY={}", desk.session.host.env["WAYLAND_DISPLAY"]),
                &format!("--env=XDG_RUNTIME_DIR={runtime}"),
                CHROME,
                "--ozone-platform=wayland",
                "--enable-wayland-ime",
                "--wayland-text-input-version=3",
                &format!("--user-data-dir={profile}"),
                "--no-first-run",
                "--force-renderer-accessibility",
                "--disable-gpu",
                "--password-store=basic",
                "--use-mock-keychain",
                "--class=mios-osk-qa-chrome",
                &format!("file://{fields}/chrome_fields.html"),
            ]);
            let title = "mios-osk-qa-chrome - Google Chrome";
            let form = desk.show(title, "Chrome", 12.0, false, &mut chrome)?;
            desk.access.focused(form.app, 8.0, &[])?;
            // The page counts what arrives in its title, and after the second time gives a password field the focus.
            let state = |desk: &Desk| states(&desk.session.log("input method")).pop().unwrap_or_default();
            let plain = |state: &Value| state["active"] == true && state["sensitive"] == false;
            until(1.0, "the input method is on for a plain field", || plain(&state(desk)))?;
            let field = state(desk)["activation_generation"].clone();
            for (at, words) in ["one", " two"].into_iter().enumerate() {
                // A change of field after the last words would be told by now.
                pause(0.4);
                let front = desk.session.json("activewindow");
                ensure(front["address"] == *form.address, "Chrome has the focus", &front)?;
                let now = state(desk);
                ensure(plain(&now) && now["activation_generation"] == field, "it is the same field", &now)?;
                desk.commit(serve, words)?;
                let title = format!("mios-osk-qa-commits-{} - Google Chrome", at + 1);
                until(6.0, &format!("{words:?} arrived once"), || desk.session.window(&title).is_some())?;
            }
            let secret = |now: &Value| now["activation_generation"] != field && now["sensitive"] == true;
            until(0.4, "the password field is another, secret one", || secret(&state(desk)))
        })
    }),
    ("a terminal reports the focus, or only the keyboard opened by hand works in it", || {
        needs(&["alacritty"])?;
        Desk::with(|desk| {
            let title = "mios-osk-qa-term";
            let mut terminal = desk.session.command("alacritty");
            terminal.args(["--title", title]);
            let form = desk.show(title, "Alacritty", 6.0, false, &mut terminal)?;
            let field = |part: &Part| part.focused && (part.editable || part.role == TERMINAL);
            desk.access.part(form.app, 6.0, "focused terminal", field).map(drop)
        })
    }),
    ("osk check tells the seat and its keyboards and leaves nothing behind", || {
        let inputd = program(INPUTD)?;
        for (env, seat) in [("", "seat0"), ("seat7", "seat7")] {
            let runtime = tempfile::tempdir()?;
            // It waits for nothing; on a busy machine its half second of work can still take over 5 seconds.
            let check = run(&inputd).args(["osk", "check"]).limit(30);
            let check = check.env("XDG_RUNTIME_DIR", runtime.path());
            let check = if env.is_empty() { check } else { check.env("XDG_SEAT", env) };
            let told: Value = serde_json::from_str(&check.ok()?)?;
            assert_eq!(told["seat"], seat);
            let about = told.as_object().unwrap();
            assert!(about.contains_key("physical_keyboard") && about.contains_key("local_graphical"));
            assert_eq!(fs::read_dir(runtime.path())?.count(), 0);
        }
        Ok(())
    }),
    ("programs under test get nothing of the person's own session", || {
        let runtime = Path::new("/run/user/1000/mios-nested-desktop-1");
        let foreign = [
            ("HOME", "/home/live"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("DISPLAY", ":0"),
            ("XAUTHORITY", "/run/user/1000/xauth"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("DBUS_SESSION_BUS_PID", "1"),
            ("AT_SPI_BUS_ADDRESS", "unix:path=/run/user/1000/at-spi/bus_0"),
            ("DBUS_STARTER_ADDRESS", "host"),
            ("DBUS_STARTER_BUS_TYPE", "session"),
            ("SESSION_MANAGER", "local/x"),
            ("DESKTOP_AUTOSTART_ID", "1"),
            ("XDG_SESSION_ID", "2"),
            ("XDG_CONFIG_HOME", "/home/live/.config"),
            ("ATSPI_DBUS_IMPLEMENTATION", "dbus-broker"),
        ];
        let mut env = foreign.map(|(k, v)| (k.to_string(), v.to_string())).into();
        private_env(&mut env, runtime);
        for (name, old) in foreign {
            ensure(env.get(name).is_none_or(|new| new != old), "it is replaced", name)?;
        }
        for name in ["DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS", "DBUS_STARTER_ADDRESS"] {
            ensure(!env.contains_key(name), "it is taken away", name)?;
        }
        assert_eq!(env["XDG_RUNTIME_DIR"], runtime.to_string_lossy());
        assert_eq!(env["ATSPI_DBUS_IMPLEMENTATION"], "dbus-daemon");
        assert_eq!(env["GSETTINGS_BACKEND"], "memory");
        for name in ["HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            ensure(Path::new(&env[name]).starts_with(runtime), "it is in the session", name)?;
        }
        Ok(())
    }),
    ("a foreign runtime folder or bus is refused, and a new accessibility bus of the desktop is seen", || {
        use std::os::unix::{fs::symlink, fs::PermissionsExt, net::UnixListener};
        let desktop = tempfile::tempdir()?;
        let at = |name: &str| desktop.path().canonicalize().unwrap().join(name);
        for (name, mode, good) in [
            ("mios-nested-desktop-1", 0o700, true),
            ("mios-nested-desktop-2", 0o755, false),
            ("other", 0o700, false),
            ("other/mios-nested-desktop-3", 0o700, false),
        ] {
            fs::create_dir(at(name))?;
            fs::set_permissions(at(name), fs::Permissions::from_mode(mode))?;
            let taken = private_folder(&at(name), desktop.path()).is_ok();
            ensure(taken == good, "the folder is judged right", name)?;
        }
        symlink(at("other"), at("mios-nested-desktop-4"))?;
        for foreign in [at("mios-nested-desktop-4"), at(""), at("none")] {
            assert!(private_folder(&foreign, desktop.path()).is_err(), "{foreign:?}");
        }

        let runtime = at("mios-nested-desktop-1");
        let own = |name: &str| format!("unix:path={}/{name}", runtime.display());
        fs::create_dir(runtime.join("at-spi"))?;
        let _open = ["session-bus", "at-spi/bus", "../bus"].map(|name| UnixListener::bind(runtime.join(name)).unwrap());
        write(&runtime.join("file"), "");
        symlink(at("bus"), runtime.join("link"))?;
        for (address, good) in [
            (own("session-bus"), true),
            (own("at-spi/bus,guid=1"), true),
            (own("../bus"), false),
            (own("link"), false),
            (own("file"), false),
            (own("none"), false),
            (own("%73ession-bus"), false),
            (own("session-bus;unix:path=/run/user/1000/bus"), false),
            ("unix:path=/run/user/1000/at-spi/bus_0".into(), false),
            ("unix:path=session-bus".into(), false),
            ("unix:abstract=host".into(), false),
        ] {
            let taken = private_bus(&address, &runtime).is_ok();
            ensure(taken == good, "the address is judged right", &address)?;
        }

        let before = sockets(&runtime);
        assert_eq!((before.len(), sockets(&runtime) == before), (1, true));
        assert!(sockets(desktop.path()).is_empty());
        fs::remove_file(runtime.join("at-spi/bus"))?;
        let _new = UnixListener::bind(runtime.join("at-spi/bus"))?;
        assert_ne!(sockets(&runtime), before);
        Ok(())
    }),
    ("the end of a case also ends what others started for it, and nothing else", || {
        let (ours, other) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let sleeper = |folder: &Path, program: &[&str]| {
            let mut sleeper = Command::new(program[0]);
            sleeper.args(&program[1..]).env("XDG_RUNTIME_DIR", folder);
            sleeper.spawn().unwrap()
        };
        // A program shows its environment a moment after it was started.
        let all_of = |children: &[&Child]| {
            let missing = |found: &Vec<u32>| children.iter().any(|child| !found.contains(&child.id()));
            wait(5.0, || Some(inside(ours.path())).filter(|found| !missing(found))).unwrap_or_default()
        };
        let sleep = ["sleep", "60"];
        let mut spared = sleeper(ours.path(), &sleep);
        let known = all_of(&[&spared]);
        let stubborn = ["sh", "-c", "trap '' TERM; while :; do sleep 0.2; done"];
        let mut left = [sleeper(ours.path(), &sleep), sleeper(ours.path(), &stubborn)];
        let mut foreign = sleeper(other.path(), &sleep);
        let started = !all_of(&left.each_ref()).is_empty();
        let swept = sweep(ours.path(), &known);
        let runs = |child: &Child| running(child.id());
        let seen = (left.each_ref().map(runs), runs(&spared), runs(&foreign));
        left.iter_mut().chain([&mut spared, &mut foreign]).for_each(|child| end(child, 0.0));
        assert!(started, "they ran");
        assert_eq!((known, seen), (vec![spared.id()], ([false; 2], true, true)));
        swept
    }),
    ("the focus is read from roles and states, never from what a field holds", || {
        let forms = fs::read_dir(repo().join(FIELDS))?.flatten();
        let forms: Vec<PathBuf> = forms.map(|form| form.path()).collect();
        assert_eq!(forms.len(), 4, "{forms:?}");
        for form in forms {
            let unwanted = ["GetText", ".get_text(", "echoMode: TextInput.Normal"];
            lacks(&fs::read_to_string(&form)?, &unwanted).map_err(|e| format!("{}: {e}", form.display()))?;
        }
        needs(&["dbus-daemon"])?;
        let folder = tempfile::tempdir()?;
        let address = format!("unix:path={}/bus", folder.path().display());
        let mut bus = Command::new("dbus-daemon");
        bus.args(["--session", "--nofork", "--nopidfile", "--address", &address]);
        let mut bus = bus.env("XDG_RUNTIME_DIR", folder.path()).spawn()?;
        let checked = (|| {
            let access = wait(5.0, || Access::connect(&address).ok()).ok_or("no bus")?;
            let seen: std::sync::Arc<Mutex<(String, Vec<String>)>> = Default::default();
            let mut app = Builder::address(address.as_str())?;
            for path in [ROOT, "/app", "/app/text", "/app/password"] {
                let thing = || Thing(path, seen.clone());
                app = app.serve_at(path, thing())?.serve_at(path, Secret(thing()))?;
                app = app.serve_at(path, Field(thing()))?;
            }
            let _app = app.name(REGISTRY)?.build()?;
            let this = ("stand-IN", 0);
            access.part(this, 1.0, "field", |part| part.editable)?;
            let lost = access.focused(this, 0.0, FRAMES).unwrap_err().to_string();
            has(&lost, &["no focused editable field; seen: Ok([Part"])?;
            access.grab(this, false)?;
            access.focused(this, 0.0, FRAMES)?;
            let secret = || Ok(access.parts(this)?.iter().any(|part| part.focused && part.role == PASSWORD));
            let holds = |what, holds: Fallible<bool>| ensure(holds?, what, access.parts(this));
            holds("the password field has no focus yet", secret().map(|found| !found))?;
            access.grab(("none", std::process::id()), true)?;
            holds("the password field has the focus", secret())?;
            holds("no terminal is active", Ok(access.focused(this, 0.0, &[TERMINAL]).is_err()))?;
            let lost = access.parts(("other", 0)).unwrap_err().to_string();
            has(&lost, &["no other (0)", "Stand-in"])?;
            let mut read = std::mem::take(&mut seen.lock().unwrap().1);
            read.dedup();
            ensure(read == ["name of /app"], "only the application's name is read", read)
        })();
        end(&mut bus, 1.0);
        checked
    }),
    ("a report has only an address, a generation and whether the field is secret", || {
        let row = r#"{"address": "0x1", "sensitive": true, "generation": 1}"#;
        let none = r#"{"address": "", "sensitive": false, "generation": 2}"#;
        let read = reports(&format!("{row}\n\n{none}\n"))?;
        assert_eq!(read, [("0x1".to_string(), true), (String::new(), false)]);
        let more = row.replace("}", r#", "text": "x"}"#);
        let less = r#"{"address": "", "sensitive": false}"#;
        for wrong in [more.as_str(), less, "mios-osk-focus: bus-closed", "[]"] {
            assert!(reports(wrong).is_err(), "{wrong}");
        }
        let log = "started\n{\"type\":\"control\",\"active\":true}\n{\"type\":\"state\",\"available\":true,\"active\":false}\n";
        assert!(stated(log, "available") && !stated(log, "active"));
        let later = format!("{log}{{\"type\":\"state\",\"active\":true}}\n{{\"type\":\"voice\"}}\n");
        assert_eq!(states(&later).pop(), Some(json!({"type": "state", "active": true})));
        assert!(stated(&later, "active") && states("no state").is_empty());
        Ok(())
    }),
];
