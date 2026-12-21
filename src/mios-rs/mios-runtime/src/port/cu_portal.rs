// AI-hint: Desktop portal calls for computer use: a screenshot through the Screenshot portal, and pointer and keyboard input through a RemoteDesktop session with a stored restore token.
// AI-related: usr/libexec/mios/mios-computer-use, src/mios-rs/mios-runtime/src/port/cu_base.rs
use super::cu_base::restore_token_path;
use crate::support::Outcome;
use std::{
    collections::HashMap,
    ffi::OsString,
    io::Write,
    os::unix::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    time::Duration,
};
use zbus::{
    blocking::{connection::Builder, Connection, MessageIterator},
    message::Type,
    zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Value},
    MatchRule, Message,
};

pub const TOOLS: &[crate::Tool] = &[];

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const DESKTOP: &str = "/org/freedesktop/portal/desktop";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const KEYBOARD_AND_POINTER: u32 = 3;
const PERSIST_UNTIL_REVOKED: u32 = 2;

type Options<'a> = HashMap<&'a str, Value<'a>>;

fn session_bus() -> Outcome<Connection> {
    // The default limit of a GDBus call.
    let connect = |bus: Builder<'_>| bus.method_timeout(Duration::from_secs(25)).build();
    match std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        Ok(list) if list.contains(';') => first_bus(&list, connect),
        _ => Ok(connect(Builder::session()?)?),
    }
}

/// Connect to the first address in a `;` list that answers. zbus takes only one address.
fn first_bus(
    list: &str,
    connect: impl Fn(Builder<'_>) -> zbus::Result<Connection>,
) -> Outcome<Connection> {
    let mut last = Err("no session bus address".into());
    for address in list.split(';').filter(|address| !address.is_empty()) {
        last = Builder::address(address)
            .and_then(&connect)
            .map_err(Into::into);
        if last.is_ok() {
            break;
        }
    }
    last
}

fn call<B>(bus: &Connection, interface: &str, method: &str, body: &B) -> zbus::Result<Message>
where
    B: serde::Serialize + DynamicType,
{
    bus.call_method(Some(PORTAL), DESKTOP, Some(interface), method, body)
}

/// Make a portal request and wait for its Response signal. `make` gets the handle token.
fn request(
    bus: &Connection,
    limit: Duration,
    make: impl FnOnce(&str) -> zbus::Result<Message>,
) -> Outcome<HashMap<String, OwnedValue>> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let token = format!("mios_cu_{}_{count}", std::process::id());
    let sender = bus.unique_name().ok_or("no session bus name")?;
    let sender = sender.trim_start_matches(':').replace('.', "_");
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(PORTAL)?
        .interface("org.freedesktop.portal.Request")?
        .member("Response")?
        .path(format!("{DESKTOP}/request/{sender}/{token}"))?
        .build();
    let mut signals = MessageIterator::for_match_rule(rule, bus, None)?;
    let reply = make(&token)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        // A signal sent straight to us bypasses the bus's sender match, so compare the owner here.
        let answer = signals.by_ref().map_while(Result::ok);
        let mut answer = answer.filter(|m| m.header().sender() == reply.header().sender());
        let _ = answer.next().map(|message| tx.send(message));
    });
    let Ok(answer) = rx.recv_timeout(limit) else {
        // Closing the connection ends the waiting thread and withdraws the request.
        let _ = bus.clone().close();
        return Err("portal request failed (no response)".into());
    };
    let (response, results): (u32, _) = answer.body().deserialize()?;
    if response != 0 {
        return Err(format!("portal request failed (response={response})").into());
    }
    Ok(results)
}

/// A non-empty string or object path among a request's results.
fn text(results: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let text = match &**results.get(key)? {
        Value::Str(text) => text.to_string(),
        Value::ObjectPath(path) => path.to_string(),
        _ => return None,
    };
    Some(text).filter(|text| !text.is_empty())
}

/// Take a screenshot through the portal and copy it to `out`; false when that did not work.
pub fn screenshot(out: &Path) -> bool {
    session_bus()
        .and_then(|bus| screenshot_on(&bus, out))
        .is_ok()
}

fn screenshot_on(bus: &Connection, out: &Path) -> Outcome<()> {
    let results = request(bus, Duration::from_secs(30), |token| {
        let options = Options::from([
            ("handle_token", token.into()),
            ("interactive", false.into()),
        ]);
        call(
            bus,
            "org.freedesktop.portal.Screenshot",
            "Screenshot",
            &("", options),
        )
    })?;
    let uri = text(&results, "uri").ok_or("the portal returned no picture")?;
    let from = file_of_uri(&uri).ok_or("the portal returned no local file")?;
    let meta = from.metadata()?;
    let same = |to: std::fs::Metadata| (to.dev(), to.ino()) == (meta.dev(), meta.ino());
    if !meta.is_file() || out.metadata().is_ok_and(same) {
        return Err("the picture cannot be copied".into());
    }
    // Not fs::copy: the portal's private file mode must not carry over.
    let mut from = std::fs::File::open(from)?;
    std::io::copy(&mut from, &mut std::fs::File::create(out)?)?;
    Ok(())
}

fn file_of_uri(uri: &str) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_once(':')?;
    let rest = rest.split(['?', '#']).next()?;
    let path = match rest.strip_prefix("//") {
        Some(after) => &after[after.find('/')?..],
        None => rest,
    };
    if !scheme.eq_ignore_ascii_case("file") || !path.starts_with('/') {
        return None;
    }
    let mut parts = path.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        let hex = part
            .get(..2)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let byte = u8::from_str_radix(hex, 16).ok()?;
        if matches!(byte, 0 | b'/') {
            return None;
        }
        bytes.push(byte);
        bytes.extend_from_slice(&part.as_bytes()[2..]);
    }
    Some(OsString::from_vec(bytes).into())
}

/// A RemoteDesktop portal session; dropping it closes the session.
pub struct InputPortal {
    bus: Connection,
    session: OwnedObjectPath,
}

impl InputPortal {
    /// Start a session. The user is asked for consent unless a stored restore token is still good.
    pub fn open() -> Outcome<Self> {
        Self::open_on(session_bus()?, &restore_token_path())
    }

    fn open_on(bus: Connection, token_file: &Path) -> Outcome<Self> {
        let limit = Duration::from_secs(60);
        let created = request(&bus, limit, |token| {
            let options = Options::from([
                ("handle_token", token.into()),
                ("session_handle_token", token.into()),
            ]);
            call(&bus, REMOTE, "CreateSession", &(options,))
        })?;
        let session =
            text(&created, "session_handle").ok_or("portal returned no session_handle")?;
        let portal = Self {
            bus,
            session: session.try_into()?,
        };
        let stored = std::fs::read_to_string(token_file).unwrap_or_default();
        request(&portal.bus, limit, |token| {
            let mut options = Options::from([
                ("handle_token", token.into()),
                ("types", KEYBOARD_AND_POINTER.into()),
                ("persist_mode", PERSIST_UNTIL_REVOKED.into()),
            ]);
            if !stored.trim().is_empty() {
                options.insert("restore_token", stored.trim().into());
            }
            let body = (&portal.session, options);
            call(&portal.bus, REMOTE, "SelectDevices", &body)
        })?;
        let started = request(&portal.bus, limit, |token| {
            let options = Options::from([("handle_token", token.into())]);
            let body = (&portal.session, "", options);
            call(&portal.bus, REMOTE, "Start", &body)
        })?;
        if let Some(token) = text(&started, "restore_token") {
            // Without a stored token the next run only asks for consent again.
            let _ = store(token_file, &token);
        }
        Ok(portal)
    }

    /// Perform one of `cu_base::INPUT_ACTIONS`.
    pub fn dispatch(&self, action: &str, args: &[String]) -> Outcome<()> {
        let arg = |index: usize| args.get(index).ok_or(format!("{action}: missing argument"));
        match action {
            "mouse-move" | "click" | "double-click" => {
                let (x, y) = (integer(arg(0)?)?, integer(arg(1)?)?);
                let body = (&self.session, Options::new(), 0u32, x as f64, y as f64);
                call(&self.bus, REMOTE, "NotifyPointerMotionAbsolute", &body)?;
                let button = match args.get(2).map(String::as_str) {
                    Some("right") => 0x111,
                    Some("middle") => 0x112,
                    _ => 0x110,
                };
                let clicks = match action {
                    "mouse-move" => 0,
                    "click" => 1,
                    _ => 2,
                };
                for _ in 0..clicks {
                    self.notify("NotifyPointerButton", button, true)?;
                    self.notify("NotifyPointerButton", button, false)?;
                }
            }
            "type" => {
                for c in args.join(" ").chars() {
                    self.notify("NotifyKeyboardKeysym", c as i32, true)?;
                    self.notify("NotifyKeyboardKeysym", c as i32, false)?;
                }
            }
            "key" | "key-combo" => {
                let keys = if action == "key" {
                    keysyms(arg(0)?)?
                } else {
                    keysyms(&args.join(" "))?
                };
                for key in &keys {
                    self.notify("NotifyKeyboardKeysym", *key, true)?;
                }
                for key in keys.iter().rev() {
                    self.notify("NotifyKeyboardKeysym", *key, false)?;
                }
            }
            _ => return Err(format!("portal: unsupported action {action}").into()),
        }
        Ok(())
    }

    fn notify(&self, method: &str, code: i32, pressed: bool) -> zbus::Result<()> {
        let body = (&self.session, Options::new(), code, u32::from(pressed));
        call(&self.bus, REMOTE, method, &body).map(drop)
    }
}

impl Drop for InputPortal {
    fn drop(&mut self) {
        let interface = Some("org.freedesktop.portal.Session");
        let _ = self
            .bus
            .call_method(Some(PORTAL), &self.session, interface, "Close", &());
    }
}

fn integer(text: &str) -> Outcome<i64> {
    let bad = |_| format!("invalid literal for int() with base 10: '{text}'");
    Ok(text.trim().parse().map_err(bad)?)
}

fn store(path: &Path, token: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(token.as_bytes())
}

/// The X keysyms of a key or a combination such as `ctrl+shift+F5`. Unknown modifiers are ignored.
pub fn keysyms(name: &str) -> Outcome<Vec<i32>> {
    let parts: Vec<_> = name
        .split(['-', '+'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let (last, modifiers) = parts.split_last().ok_or("no key named")?;
    let modifier = |part: &&str| match part.to_lowercase().as_str() {
        "ctrl" | "control" => Some(0xFFE3),
        "alt" => Some(0xFFE9),
        "shift" => Some(0xFFE1),
        "super" | "win" => Some(0xFFEB),
        "meta" => Some(0xFFE7),
        _ => None,
    };
    let mut keys: Vec<i32> = modifiers.iter().filter_map(modifier).collect();
    let lower = last.to_lowercase();
    let function = || lower.strip_prefix('f')?.parse::<u16>().ok();
    let mut chars = last.chars();
    keys.push(match (lower.as_str(), chars.next(), chars.next()) {
        ("enter" | "return", ..) => 0xFF0D,
        ("tab", ..) => 0xFF09,
        ("escape" | "esc", ..) => 0xFF1B,
        ("backspace", ..) => 0xFF08,
        ("delete", ..) => 0xFFFF,
        ("up", ..) => 0xFF52,
        ("down", ..) => 0xFF54,
        ("left", ..) => 0xFF51,
        ("right", ..) => 0xFF53,
        ("home", ..) => 0xFF50,
        ("end", ..) => 0xFF57,
        ("space", ..) => 0x20,
        (_, Some(only), None) => only as i32,
        _ => {
            let number = function().ok_or_else(|| format!("unknown key for portal: {last}"))?;
            0xFFBE + i32::from(number) - 1 // XK_F1 is 0xFFBE.
        }
    });
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        sync::{Arc, Mutex},
    };
    use zbus::zvariant::Structure;

    const SESSION: &str = "/org/freedesktop/portal/desktop/session/x/t";

    struct Bus(Child, String, Arc<Mutex<Vec<String>>>);
    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    impl Bus {
        fn client(&self) -> Connection {
            let builder = Builder::address(self.1.as_str()).unwrap();
            let builder = builder.method_timeout(Duration::from_secs(5));
            builder.build().unwrap()
        }
        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut self.2.lock().unwrap())
        }
    }

    /// A private bus with a portal that records its calls, answers `deny` with response 1 and
    /// ignores `mute`. None when this machine has no dbus-daemon.
    fn portal(deny: &'static str, mute: &'static str, uri: String) -> Option<Bus> {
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
        let bus = Bus(daemon, address.trim().into(), Arc::default());
        let (server, seen) = (bus.client(), bus.2.clone());
        let calls = MessageIterator::from(&server);
        server.request_name(PORTAL).unwrap();
        std::thread::spawn(move || {
            for message in calls.map_while(Result::ok) {
                let header = message.header();
                let method = header.member().map(|m| m.to_string()).unwrap_or_default();
                if header.message_type() != Type::MethodCall {
                    continue;
                }
                let body = message.body();
                let Ok(body) = body.deserialize::<Structure>() else {
                    seen.lock().unwrap().push(method);
                    server.reply(&header, &()).unwrap();
                    continue;
                };
                let options = body.fields().iter().rev().find_map(|field| match field {
                    Value::Dict(options) => Some(options.try_clone().unwrap()),
                    _ => None,
                });
                let options: HashMap<String, OwnedValue> = options.unwrap().try_into().unwrap();
                let mut shown: Vec<_> = body.fields().iter().map(shown).collect();
                shown.insert(0, method.clone());
                let token = text(&options, "handle_token");
                let line = shown.join(" ");
                let line = line.replace(token.as_deref().unwrap_or("\0"), "TOKEN");
                seen.lock().unwrap().push(line);
                server.reply(&header, &()).unwrap();
                let Some(token) = token.filter(|_| method != mute) else {
                    continue;
                };
                let caller = header.sender().unwrap().to_string();
                let path = format!(
                    "{DESKTOP}/request/{}/{token}",
                    caller[1..].replace('.', "_")
                );
                let results = Options::from(match method.as_str() {
                    "CreateSession" => [("session_handle", SESSION.into())],
                    "Start" => [("restore_token", "tok-new".into())],
                    _ => [("uri", uri.as_str().into())],
                });
                let code = u32::from(method == deny);
                let interface = "org.freedesktop.portal.Request";
                // A forged answer from another bus client must not count.
                let forger = Builder::address(address.trim()).unwrap().build().unwrap();
                let to = Some(caller.as_str());
                let bad = (9u32, Options::new());
                forger
                    .emit_signal(to, path.as_str(), interface, "Response", &bad)
                    .unwrap();
                let body = (code, results);
                server
                    .emit_signal(to, path, interface, "Response", &body)
                    .unwrap();
            }
        });
        Some(bus)
    }

    /// The fields as text, with option keys in order.
    fn shown(field: &Value) -> String {
        let Value::Dict(options) = field else {
            return field.to_string();
        };
        let mut rows: Vec<_> = options.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        rows.sort();
        format!("{{{}}}", rows.join(", "))
    }

    fn act(portal: &InputPortal, action: &str, args: &[&str]) -> Outcome<()> {
        let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
        portal.dispatch(action, &args)
    }

    #[test]
    fn a_session_sends_what_the_python_sent() {
        let Some(bus) = portal("", "", String::new()) else {
            return eprintln!("skipped: no dbus-daemon");
        };
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("state/mios/tok");
        let session = InputPortal::open_on(bus.client(), &token).unwrap();
        assert_eq!(
            bus.calls(),
            [
                r#"CreateSession {"handle_token": <"TOKEN">, "session_handle_token": <"TOKEN">}"#
                    .to_owned(),
                format!(
                    r#"SelectDevices objectpath "{SESSION}" {{"handle_token": <"TOKEN">, "persist_mode": <uint32 2>, "types": <uint32 3>}}"#
                ),
                format!(r#"Start objectpath "{SESSION}" "" {{"handle_token": <"TOKEN">}}"#),
            ]
        );
        assert_eq!(std::fs::read_to_string(&token).unwrap(), "tok-new");
        assert_eq!(token.metadata().unwrap().mode() & 0o777, 0o600);

        act(&session, "click", &["10", "20", "right"]).unwrap();
        act(&session, "mouse-move", &["1", "2"]).unwrap();
        act(&session, "type", &["é", "€"]).unwrap();
        act(&session, "key-combo", &["ctrl+F5"]).unwrap();
        let refused = act(&session, "click", &["abc", "2"]).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "invalid literal for int() with base 10: 'abc'"
        );
        assert!(act(&session, "click", &["1"]).is_err());
        assert!(act(&session, "scroll", &["1"]).is_err());
        drop(session);
        let to = |rest: &str| format!(r#"objectpath "{SESSION}" {{}} {rest}"#);
        let mut expected = vec![
            format!("NotifyPointerMotionAbsolute {}", to("uint32 0 10. 20.")),
            format!("NotifyPointerButton {}", to("273 uint32 1")),
            format!("NotifyPointerButton {}", to("273 uint32 0")),
            format!("NotifyPointerMotionAbsolute {}", to("uint32 0 1. 2.")),
        ];
        for (key, pressed) in [
            (233, 1),
            (233, 0),
            (32, 1),
            (32, 0),
            (8364, 1),
            (8364, 0),
            (65507, 1),
            (65474, 1),
            (65474, 0),
            (65507, 0),
        ] {
            let rest = to(&format!("{key} uint32 {pressed}"));
            expected.push(format!("NotifyKeyboardKeysym {rest}"));
        }
        expected.push("Close".into());
        assert_eq!(bus.calls(), expected);

        std::fs::write(&token, " old\n").unwrap();
        drop(InputPortal::open_on(bus.client(), &token).unwrap());
        assert!(bus.calls()[1].contains(r#""restore_token": <"old">"#));
    }

    #[test]
    fn a_refused_or_silent_portal_is_an_error() {
        let Some(bus) = portal("Start", "SelectDevices", String::new()) else {
            return eprintln!("skipped: no dbus-daemon");
        };
        let list = format!("unix:path=/nonexistent;{};", bus.1);
        assert!(first_bus(&list, |bus| bus.build()).is_ok());
        assert!(first_bus("unix:path=/nonexistent;", |bus| bus.build()).is_err());
        let client = bus.client();
        let ask = |method: &str| {
            request(&client, Duration::from_millis(500), |token| {
                let options = Options::from([("handle_token", token.into())]);
                call(&client, REMOTE, method, &("", options))
            })
            .unwrap_err()
            .to_string()
        };
        assert_eq!(ask("Start"), "portal request failed (response=1)");
        assert_eq!(ask("SelectDevices"), "portal request failed (no response)");
        assert!(client.inner().is_closed());
    }

    #[test]
    fn a_screenshot_is_copied_without_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let (from, out) = (dir.path().join("s p.png"), dir.path().join("out.png"));
        store(&from, "PNGDATA").unwrap();
        let uri = format!("file://{}/s%20p.png", dir.path().display());
        let Some(bus) = portal("", "", uri) else {
            return eprintln!("skipped: no dbus-daemon");
        };
        screenshot_on(&bus.client(), &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"PNGDATA");
        assert_ne!(out.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            bus.calls(),
            [r#"Screenshot "" {"handle_token": <"TOKEN">, "interactive": <false>}"#]
        );
        assert!(screenshot_on(&bus.client(), &from).is_err());
        assert_eq!(std::fs::read(&from).unwrap(), b"PNGDATA");
    }

    #[test]
    fn file_uris_and_key_names() {
        let path = |uri| file_of_uri(uri).map(|path| path.into_os_string().into_vec());
        for (uri, expected) in [
            ("file:///a%20b", &b"/a b"[..]),
            ("file:/a", b"/a"),
            ("FILE://localhost/a?b", b"/a"),
            ("file:///a#b", b"/a"),
            ("file:///%FF", b"/\xff"),
        ] {
            assert_eq!(path(uri).as_deref(), Some(expected), "{uri}");
        }
        for uri in [
            "file:///a%2Fb",
            "file:///a%zz",
            "file:///a%é",
            "file:///%00",
            "file:a",
            "file://",
            "http://a/b",
        ] {
            assert_eq!(path(uri), None, "{uri}");
        }
        assert_eq!(keysyms("hyper + Shift-f12").unwrap(), [0xFFE1, 0xFFC9]);
        assert_eq!(keysyms("f").unwrap(), [102]);
        assert_eq!(keysyms("Win+D").unwrap(), [0xFFEB, 68]);
        assert!(keysyms("ctrl+pagedown").is_err() && keysyms("+").is_err());
    }
}
