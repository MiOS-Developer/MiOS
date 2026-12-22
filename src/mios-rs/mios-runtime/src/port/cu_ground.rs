// AI-hint: Finds an element on the desktop by its text, in the accessibility tree first and with the vision tool when that has no match, and clicks what the vision tool finds.
// AI-related: usr/libexec/mios/mios-computer-use, usr/libexec/mios/mios-pc-vision, usr/libexec/mios/mios-cu-verify, src/mios-rs/mios-runtime/src/port/cu_base.rs
use super::{
    cu_base::{cfg, which},
    cu_input::do_input,
    cu_screen::capture,
};
use crate::support::{run, Finished, Json, Outcome};
use std::{collections::HashSet, time::Duration};
use zbus::{
    blocking::{connection::Builder, Connection},
    zvariant::{DynamicDeserialize, DynamicType, OwnedObjectPath, OwnedValue},
};

pub const TOOLS: &[crate::Tool] = &[];

const VISION: &str = "mios-pc-vision";
const VERIFY: &str = "mios-cu-verify";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const DEEPEST: u32 = 25;
/// How long libatspi lets an application it has just met take to answer.
const PATIENCE: Duration = Duration::from_secs(15);

/// What libatspi calls each role number. Toolkits have names of their own (GTK 4 says "text box" for
/// an "entry"), so an application's name is used only for a role that has none here.
const ROLES: &str = "\
    invalid,accelerator label,alert,animation,arrow,calendar,canvas,check box,\
    check menu item,color chooser,column header,combo box,date editor,desktop icon,\
    desktop frame,dial,dialog,directory pane,drawing area,file chooser,filler,\
    focus traversable,font chooser,frame,glass pane,html container,icon,image,\
    internal frame,label,layered pane,list,list item,menu,menu bar,menu item,\
    option pane,page tab,page tab list,panel,password text,popup menu,progress bar,\
    push button,radio button,radio menu item,root pane,row header,scroll bar,\
    scroll pane,separator,slider,spin button,split pane,status bar,table,table cell,\
    table column header,table row header,tearoff menu item,terminal,text,toggle button,\
    tool bar,tool tip,tree,tree table,unknown,viewport,window,,header,footer,\
    paragraph,ruler,application,autocomplete,editbar,embedded,entry,chart,caption,\
    document frame,heading,page,section,redundant object,form,link,\
    input method window,table row,tree item,document spreadsheet,document presentation,\
    document text,document web,document email,comment,list box,grouping,image map,\
    notification,info bar,level bar,title bar,block quote,audio,video,definition,\
    article,landmark,log,marquee,math,rating,timer,static,math fraction,math root,\
    subscript,superscript,description list,description term,description value,footnote,\
    content deletion,content insertion,mark,suggestion,push button menu";

/// An accessible object: its application's bus name and its path.
type Node = (String, OwnedObjectPath);

struct Hit {
    name: String,
    role: String,
    /// x, y, width and height on the screen.
    area: (i32, i32, i32, i32),
}

impl Hit {
    fn centre(&self) -> (i64, i64) {
        let (x, y, w, h) = self.area;
        let middle = |from: i32, size: i32| i64::from(from) + i64::from(size).div_euclid(2);
        (middle(x, w), middle(y, h))
    }
}

struct Search {
    bus: Connection,
    /// Applications that let a call time out. Asking them again would cost the same wait each time.
    hung: HashSet<String>,
    query: String,
    /// Stop at the first element whose name, not role, matches.
    first_name: bool,
    hits: Vec<Hit>,
}

/// Connect to the first address in a D-Bus address list that answers. zbus takes only one address.
fn connect(addresses: &str) -> Outcome<Connection> {
    let mut last = Err("no bus address".into());
    for address in addresses.split(';').filter(|address| !address.is_empty()) {
        last = Builder::address(address)
            .and_then(|bus| bus.method_timeout(PATIENCE).build())
            .map_err(Into::into);
        if last.is_ok() {
            break;
        }
    }
    last
}

fn accessibility_bus() -> Outcome<Connection> {
    if let Ok(address) = std::env::var("AT_SPI_BUS_ADDRESS") {
        return connect(&address);
    }
    let session = match std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        Ok(addresses) => connect(&addresses)?,
        Err(_) => Builder::session()?.method_timeout(PATIENCE).build()?,
    };
    let bus = "org.a11y.Bus";
    let reply = session.call_method(Some(bus), "/org/a11y/bus", Some(bus), "GetAddress", &())?;
    connect(&reply.body().deserialize::<String>()?)
}

impl Search {
    /// The elements that match `query`, in tree order.
    fn run(query: &str, first_name: bool) -> Outcome<Vec<Hit>> {
        let mut search = Search {
            bus: accessibility_bus()?,
            hung: HashSet::new(),
            query: query.to_lowercase(),
            first_name,
            hits: vec![],
        };
        let desktop = OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root")?;
        search.visit(&("org.a11y.atspi.Registry".into(), desktop), 0);
        Ok(search.hits)
    }

    fn ask<T>(
        &mut self,
        node: &Node,
        interface: &str,
        method: &str,
        body: &(impl serde::Serialize + DynamicType),
    ) -> Option<T>
    where
        T: for<'d> DynamicDeserialize<'d>,
    {
        if self.hung.contains(&node.0) {
            return None;
        }
        let to = Some(node.0.as_str());
        match self
            .bus
            .call_method(to, &node.1, Some(interface), method, body)
        {
            Ok(reply) => reply.body().deserialize().ok(),
            Err(zbus::Error::InputOutput(e)) if e.kind() == std::io::ErrorKind::TimedOut => {
                self.hung.insert(node.0.clone());
                None
            }
            Err(_) => None,
        }
    }

    fn role(&mut self, node: &Node) -> Option<String> {
        let number: u32 = self.ask(node, ACCESSIBLE, "GetRole", &())?;
        let known = ROLES.split(',').nth(number as usize);
        match known.filter(|name| !name.is_empty()) {
            Some(name) => Some(name.into()),
            None => self.ask(node, ACCESSIBLE, "GetRoleName", &()),
        }
    }

    /// Look at `node` and everything below it. As in libatspi, an object that does not tell its name
    /// counts as nameless, and one that does not tell its role is skipped with all it holds.
    fn visit(&mut self, node: &Node, depth: u32) {
        let property = (ACCESSIBLE, "Name");
        let name: Option<OwnedValue> =
            self.ask(node, "org.freedesktop.DBus.Properties", "Get", &property);
        let name = name.and_then(|name| String::try_from(name).ok());
        let name = name.unwrap_or_default();
        let Some(role) = self.role(node) else {
            return;
        };
        let matches = |text: &str| text.to_lowercase().contains(&self.query);
        if matches(&name) || (!self.first_name && matches(&role)) {
            const SCREEN: u32 = 0;
            let area = self.ask(node, "org.a11y.atspi.Component", "GetExtents", &SCREEN);
            if let Some(area) = area.filter(|area: &(i32, i32, i32, i32)| area.2 > 0) {
                self.hits.push(Hit { name, role, area });
            }
        }
        if depth == DEEPEST {
            return;
        }
        let children: Option<Vec<Node>> = self.ask(node, ACCESSIBLE, "GetChildren", &());
        for child in children.unwrap_or_default() {
            if self.first_name && !self.hits.is_empty() {
                return;
            }
            if child.1.as_str() != "/org/a11y/atspi/null" {
                self.visit(&child, depth + 1);
            }
        }
    }
}

/// Print the elements whose name or role contains `query`, smallest first, with their centres.
pub fn atspi_query(query: &str, as_json: bool) -> Outcome<i32> {
    let mut hits = Search::run(query, false)
        .map_err(|e| format!("AT-SPI unavailable ({e}); use `ground` for vision fallback"))?;
    hits.sort_by_key(|hit| i64::from(hit.area.2) * i64::from(hit.area.3));
    let rows = hits.into_iter().map(|hit| (hit.centre(), hit));
    if !as_json {
        for ((x, y), hit) in rows {
            println!("{x},{y}\t{}\t{}", hit.role, hit.name);
        }
        return Ok(0);
    }
    let rows = rows.map(|((x, y), hit)| {
        dict([
            ("name", Json::Str(hit.name)),
            ("role", Json::Str(hit.role)),
            ("x", Json::Int(x)),
            ("y", Json::Int(y)),
            ("w", Json::Int(hit.area.2.into())),
            ("h", Json::Int(hit.area.3.into())),
        ])
    });
    let found = dict([
        ("query", Json::Str(query.into())),
        ("matches", Json::List(rows.collect())),
    ]);
    println!("{}", found.dumps(false, true));
    Ok(0)
}

/// Print where to click for `query`; the vision tool's own answer and status when the
/// accessibility tree has no element of that name.
pub fn ground(query: &str) -> Outcome<i32> {
    let hits = Search::run(query, true).unwrap_or_default();
    if let Some(hit) = hits.first() {
        let (x, y) = hit.centre();
        let reasoning = format!("matched {} '{query}'", hit.role);
        let found = dict([
            ("x", Json::Int(x)),
            ("y", Json::Int(y)),
            ("confidence", Json::Float(0.99)),
            ("source", Json::Str("atspi".into())),
            ("reasoning", Json::Str(reasoning)),
        ]);
        println!("{}", found.dumps(false, true));
        return Ok(0);
    }
    if which(VISION).is_none() {
        return Err("no AT-SPI match and mios-pc-vision not on PATH".into());
    }
    let seen = look(query)?;
    print!("{}", String::from_utf8_lossy(&seen.stdout));
    if seen.code != 0 {
        eprint!("{}", String::from_utf8_lossy(&seen.stderr));
    }
    Ok(seen.code)
}

/// Find `query` on a fresh screenshot, click it, and check the result when
/// `[computer_use].verify_after_act` is on.
pub fn cu_act(query: &str, button: &str, as_json: bool) -> Outcome<i32> {
    let seen = look(query)?;
    let answer = String::from_utf8_lossy(&seen.stdout);
    if seen.code != 0 {
        eprint!("{}", String::from_utf8_lossy(&seen.stderr));
        return Err(format!("cu_act: ground failed for '{query}'").into());
    }
    let Ok(mut result @ Json::Dict(_)) = Json::parse(&answer) else {
        return Err(format!("cu_act: invalid json from {VISION}: {answer}").into());
    };
    let side = |key| match result.get(key) {
        None => Ok(-1),
        Some(Json::Int(at)) => Ok(*at),
        Some(_) => Err(format!("cu_act: {VISION} gave no whole number for {key}")),
    };
    let (x, y) = (side("x")?, side("y")?);
    if x < 0 || y < 0 {
        set(&mut result, "ok", Json::Bool(false));
        let reasoning = format!("cu_act: could not locate '{query}'");
        set(&mut result, "reasoning", Json::Str(reasoning));
        println!("{}", result.dumps(false, true));
        return Ok(1);
    }
    do_input("click", &[x.to_string(), y.to_string(), button.into()])?;
    let wanted = cfg("computer_use", "verify_after_act");
    let verdict =
        if wanted.is_some_and(|on| on.as_bool() != Some(false) && on.as_integer() != Some(0)) {
            verify(query)?
        } else {
            let reasoning = Json::Str("verify_after_act is false".into());
            dict([("ok", Json::Bool(true)), ("reasoning", reasoning)])
        };
    let ok = verdict.get("ok").cloned().unwrap_or(Json::Bool(false));
    let code = i32::from(ok != Json::Bool(true));
    set(&mut result, "verify", verdict);
    set(&mut result, "ok", ok);
    if as_json {
        println!("{}", result.dumps(false, true));
    }
    Ok(code)
}

/// What the vision tool says about `query` on a fresh screenshot.
fn look(query: &str) -> Outcome<Finished> {
    let shot = tempfile::Builder::new().suffix(".png").tempfile()?;
    let shot = shot.into_temp_path();
    let path = shot.to_str().ok_or("unusable temporary directory")?;
    capture(path)?;
    Ok(run(&[VISION, path, query], None, None).map_err(|e| format!("{VISION}: {e}"))?)
}

/// Give the click a second to show, then ask the verify tool about the screen.
fn verify(query: &str) -> Outcome<Json> {
    std::thread::sleep(Duration::from_secs(1));
    let question = format!("was '{query}' successfully clicked and did the screen update?");
    let done = run(&[VERIFY, &question, "--json"], None, None);
    let done = done.map_err(|e| format!("{VERIFY}: {e}"))?;
    if done.code != 0 {
        eprint!("{}", String::from_utf8_lossy(&done.stderr));
        return Err("cu_act: verify failed".into());
    }
    let answer = Json::parse(&String::from_utf8_lossy(&done.stdout));
    Ok(answer.map_err(|e| format!("cu_act: invalid json from {VERIFY}: {e}"))?)
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn set(dict: &mut Json, key: &str, value: Json) {
    if let Json::Dict(rows) = dict {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.into(), value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{BufRead, BufReader},
        os::unix::fs::PermissionsExt,
        path::Path,
        process::{Child, Command, Stdio},
    };
    use zbus::{blocking::MessageIterator, message::Type, zvariant::Value};

    const NODES: &str = "/org/a11y/atspi/accessible/";

    struct Bus(Child, String);
    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Name and role number (None: an error reply), area and children of a node of the desktop below.
    #[allow(clippy::type_complexity)]
    fn node(
        id: &str,
    ) -> Option<(
        Option<&str>,
        Option<u32>,
        Option<(i32, i32, i32, i32)>,
        &[&'static str],
    )> {
        let button = Some(43);
        Some(match id {
            "root" => (
                Some("main"),
                Some(14),
                Some((0, 0, 1024, 768)),
                &["app", "bad", "mute"],
            ),
            "app" => (Some("Editor"), Some(75), None, &["win"]),
            "win" => (
                Some("Notes - Editor"),
                Some(23),
                Some((10, 20, 801, 601)),
                &["wide", "thin", "hidden", "label"],
            ),
            "wide" => (Some("Save As"), button, Some((100, 50, 81, 31)), &[]),
            "thin" => (Some("Save"), button, Some((20, 50, 41, -3)), &[]),
            "hidden" => (Some("save hidden"), button, Some((0, 0, 0, 0)), &[]),
            "label" => (Some("Ümlaut é"), Some(130), Some((1, 2, 3, 4)), &[]),
            "bad" => (None, Some(75), None, &["thin"]),
            "mute" => (Some("saved"), None, Some((0, 0, 9, 9)), &["thin"]),
            _ => return None,
        })
    }

    /// A private bus that is both the session bus and the accessibility bus of a small desktop.
    /// None when this machine has no dbus-daemon.
    fn desktop() -> Option<Bus> {
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let bus = Bus(daemon, address.trim().into());
        let server = connect(&bus.1).unwrap();
        let calls = MessageIterator::from(&server);
        server.request_name("org.a11y.Bus").unwrap();
        server.request_name("org.a11y.atspi.Registry").unwrap();
        let own = server.unique_name().unwrap().to_string();
        std::thread::spawn(move || {
            for message in calls.map_while(Result::ok) {
                let header = message.header();
                if header.message_type() != Type::MethodCall {
                    continue;
                }
                let path = header.path().unwrap().as_str();
                let found = node(path.trim_start_matches(NODES));
                let sent = match (header.member().unwrap().as_str(), found) {
                    ("GetAddress", _) => server.reply(&header, &address.trim()),
                    ("Get", Some((Some(name), ..))) => server.reply(&header, &Value::from(name)),
                    ("GetRole", Some((_, Some(role), ..))) => server.reply(&header, &role),
                    ("GetRoleName", Some(_)) => server.reply(&header, &"own name"),
                    ("GetExtents", Some((_, _, Some(area), _))) => server.reply(&header, &(area,)),
                    ("GetChildren", Some((.., children))) => {
                        let path = |id| OwnedObjectPath::try_from(format!("{NODES}{id}")).unwrap();
                        let nodes = children.iter().map(|id| (own.clone(), path(id)));
                        server.reply(&header, &nodes.collect::<Vec<Node>>())
                    }
                    _ => server.reply_error(&header, "org.freedesktop.DBus.Error.Failed", &"no"),
                };
                sent.unwrap();
            }
        });
        Some(bus)
    }

    /// Runs one public function in the process `call` starts, where the environment is a desktop.
    #[test]
    fn child() {
        let Ok(call) = std::env::var("CU_GROUND_CALL") else {
            return;
        };
        let words: Vec<&str> = call.split('|').collect();
        println!("\n--");
        let done = match words[0] {
            "query" => atspi_query(words[1], false),
            "json" => atspi_query(words[1], true),
            "ground" => ground(words[1]),
            "verify" => verify(words[1]).map(|said| {
                println!("{}", said.dumps(false, true));
                0
            }),
            _ => cu_act(words[1], "left", true),
        };
        match done {
            Ok(code) => println!("={code}"),
            Err(e) => println!("!{e}"),
        }
    }

    /// The lines `call` prints, except the screenshot tool's, then its status or its error.
    fn call(bus: &str, dir: &Path, call: &str) -> String {
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "port::cu_ground::tests::child", "--nocapture"])
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", dir.join("bin").display()),
            )
            .env("HOME", dir)
            .env("TMPDIR", dir.join("tmp"))
            .env("DBUS_SESSION_BUS_ADDRESS", bus)
            .env("MIOS_CU_CAPTURE_BACKEND", "grim")
            .env("MIOS_CU_INPUT_BACKEND", "none")
            .env("CU_GROUND_CALL", call)
            .output()
            .unwrap();
        let text = String::from_utf8(done.stdout).unwrap();
        let lines = text.lines().skip_while(|line| *line != "--");
        let lines = lines
            .skip(1)
            .filter(|line| !line.contains("screenshot saved"));
        let mut shown = vec![];
        for line in lines {
            shown.push(line);
            if line.starts_with(['=', '!']) {
                break;
            }
        }
        shown.join("\n")
    }

    /// A home with these commands on PATH; `grim` always works.
    fn home(stubs: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("bin")).unwrap();
        fs::create_dir(dir.path().join("tmp")).unwrap();
        for (name, body) in stubs.iter().chain(&[("grim", "echo png >\"$1\"")]) {
            let stub = dir.path().join("bin").join(name);
            fs::write(&stub, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    #[test]
    fn the_accessibility_tree_answers_like_libatspi() {
        let Some(bus) = desktop() else {
            return eprintln!("skipped: no dbus-daemon");
        };
        let dir = home(&[]);
        let ask = |what: &str| call(&bus.1, dir.path(), what);
        let thin = r#"{"name": "Save", "role": "push button", "x": 40, "y": 48, "w": 41, "h": -3}"#;
        assert_eq!(
            ask("json|save"),
            format!(
                r#"{{"query": "save", "matches": [{thin}, {thin}, {{"name": "Save As", "role": "push button", "x": 140, "y": 65, "w": 81, "h": 31}}]}}
=0"#
            )
        );
        assert_eq!(
            ask("json|é"),
            r#"{"query": "\u00e9", "matches": [{"name": "\u00dcmlaut \u00e9", "role": "own name", "x": 2, "y": 4, "w": 3, "h": 4}]}
=0"#
        );
        assert_eq!(
            ask("query|FRAME"),
            "410,320\tframe\tNotes - Editor\n512,384\tdesktop frame\tmain\n=0"
        );
        assert_eq!(
            ask("ground|save"),
            r#"{"x": 140, "y": 65, "confidence": 0.99, "source": "atspi", "reasoning": "matched push button 'save'"}
=0"#
        );
        assert_eq!(
            ask("ground|push"),
            "!no AT-SPI match and mios-pc-vision not on PATH"
        );
    }

    #[test]
    fn vision_grounds_and_guards_the_click() {
        let vision = r#"[ -s "$1" ] || exit 9
case $2 in
gone) echo '{"x": -1, "y": 4, "reasoning": "none", "confidence": 0.0}';;
down) echo no model >&2; exit 3;;
junk) echo hello;;
*) echo '{"x": 5, "y": 6}';;
esac"#;
        let dir = home(&[
            (VISION, vision),
            (
                VERIFY,
                r#"case $1 in *"'no'"*) exit 1;; esac; echo "{\"ok\": true, \"asked\": \"$1 $2\"}""#,
            ),
        ]);
        let none = "unix:path=/nonexistent";
        let ask = |what: &str| call(none, dir.path(), what);
        assert!(ask("json|save").starts_with("!AT-SPI unavailable ("));
        assert_eq!(ask("ground|save"), "{\"x\": 5, \"y\": 6}\n=0");
        assert_eq!(ask("ground|down"), "=3");
        assert_eq!(
            ask("act|gone"),
            r#"{"x": -1, "y": 4, "reasoning": "cu_act: could not locate 'gone'", "confidence": 0.0, "ok": false}
=1"#
        );
        assert_eq!(ask("act|down"), "!cu_act: ground failed for 'down'");
        assert_eq!(
            ask("act|junk"),
            "!cu_act: invalid json from mios-pc-vision: hello"
        );
        assert_eq!(
            ask("act|save"),
            "!unknown input_backend 'none' (auto|portal|uinput)"
        );
        assert_eq!(
            ask("verify|save"),
            r#"{"ok": true, "asked": "was 'save' successfully clicked and did the screen update? --json"}
=0"#
        );
        assert_eq!(ask("verify|no"), "!cu_act: verify failed");
        let left = fs::read_dir(dir.path().join("tmp")).unwrap().count();
        assert_eq!(left, 0, "a screenshot was left behind");
    }
}
