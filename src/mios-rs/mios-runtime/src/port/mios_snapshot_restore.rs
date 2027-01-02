// AI-hint: Replaces Steam's own toast windows with desktop notifications: follows the Hyprland event socket, sends notify-send, closes the window.
// AI-related: usr/libexec/mios/mios-steam-notify-bridge, usr/lib/systemd/user/mios-steam-bridge.service, usr/share/mios/hyprland/hyprland.conf
use crate::support::{self, Json, Outcome};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, ErrorKind, Read},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    thread::{sleep, spawn},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-steam-notify-bridge", main)];

const USAGE: &str = "usage: mios-steam-notify-bridge [-h] [--test-event TEST_EVENT] [--dry-run]
                                [--once]
";
const HELP: &str = "
MiOS Steam Notification Bridge

options:
  -h, --help            show this help message and exit
  --test-event TEST_EVENT
                        Simulate a single Hyprland socket2 event line and exit
  --dry-run             Do not execute notify-send or hyprctl commands
  --once                Exit after intercepting the first matching event
";
const RETRY: Duration = Duration::from_secs(2);
const LINE_LIMIT: u64 = 64 * 1024;

/// A toast is being handled, so a stop request waits until its window is closed.
static BUSY: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop(_: libc::c_int) {
    if BUSY.load(SeqCst) {
        STOP.store(true, SeqCst);
    } else {
        // SAFETY: _exit is async-signal-safe.
        unsafe { libc::_exit(0) }
    }
}

fn find_socket() -> Option<PathBuf> {
    let set = |name| env::var_os(name).filter(|value| !value.is_empty());
    let runtime = set("XDG_RUNTIME_DIR").map_or_else(
        // SAFETY: getuid cannot fail.
        || PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })),
        PathBuf::from,
    );
    let hypr = runtime.join("hypr");
    let own = set("HYPRLAND_INSTANCE_SIGNATURE").map(|signature| hypr.join(signature));
    let others = fs::read_dir(&hypr).into_iter().flatten().flatten();
    own.into_iter()
        .chain(others.map(|entry| entry.path()))
        .map(|instance| instance.join(".socket2.sock"))
        .find(|socket| socket.exists())
}

fn is_toast(title: &str) -> bool {
    const PREFIX: &[u8] = b"notificationtoasts_";
    title
        .as_bytes()
        .get(..PREFIX.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(PREFIX))
}

/// The address, class and title of a newly opened Steam toast window.
fn toast(line: &str) -> Option<[&str; 3]> {
    let mut parts = line.trim().strip_prefix("openwindow>>")?.splitn(4, ',');
    let mut next = || parts.next().map(str::trim);
    let (address, _workspace, class, title) = (next()?, next()?, next()?, next()?);
    (class.eq_ignore_ascii_case("steam") && is_toast(title)).then_some([address, class, title])
}

/// The most specific text `hyprctl clients -j` has for the window, if any is more than the toast's own name.
fn body(clients: &[u8], address: &str) -> Option<String> {
    let address = address.to_lowercase();
    let address = address.strip_prefix("0x").unwrap_or(&address);
    let clients: Vec<Json> = serde_json::from_slice(clients).ok()?;
    let text = |client: &Json, key| client.get(key).and_then(Json::as_str).map(str::to_owned);
    let client = clients.iter().find(|client| {
        text(client, "address")
            .is_some_and(|a| a.to_lowercase().strip_prefix("0x") == Some(address))
    })?;
    ["initialTitle", "title"]
        .into_iter()
        .filter_map(|key| text(client, key))
        .find(|title| !title.is_empty() && !is_toast(title))
}

/// The address comes from an event line, so only plain hex may enter the compositor's Lua expression.
fn close_request(address: &str) -> Outcome<String> {
    let hex = address.strip_prefix("0x").unwrap_or(address);
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("not a window address: {address:?}").into());
    }
    Ok(format!(
        "hl.dsp.window.close({{window = \"address:0x{hex}\"}})"
    ))
}

/// The window list, if hyprctl gives it in time. support::run waits for whatever still holds
/// the output after a kill, so a thread does that waiting and this limit holds regardless.
fn clients() -> Option<Vec<u8>> {
    const LIMIT: Duration = Duration::from_secs(1);
    let (send, receive) = mpsc::channel();
    spawn(move || {
        send.send(support::run(
            &["hyprctl", "clients", "-j"],
            None,
            Some(LIMIT),
        ))
    });
    let done = receive.recv_timeout(LIMIT + LIMIT / 5).ok()?.ok()?;
    (done.code == 0).then_some(done.stdout)
}

fn handle(line: &str, dry_run: bool) -> Option<Json> {
    let [address, class, title] = toast(line)?;
    let body = clients()
        .and_then(|clients| body(&clients, address))
        .unwrap_or_else(|| "Steam notification".into());
    if !dry_run {
        let notify = ["notify-send", "-a", "Steam", "-i", "steam", "Steam", &body];
        if let Err(error) = support::run(&notify, None, None) {
            eprintln!("Failed to dispatch notify-send: {error}");
        }
        let closed = close_request(address).and_then(|request| {
            Ok(support::run(
                &["hyprctl", "dispatch", &request],
                None,
                None,
            )?)
        });
        if let Err(error) = closed {
            eprintln!("Failed to close toast window: {error}");
        }
    }
    let row = |key: &str, value: &str| (key.to_owned(), Json::Str(value.to_owned()));
    Some(Json::Dict(vec![
        ("intercepted".into(), Json::Bool(true)),
        row("address", address),
        row("class", class),
        row("title", title),
        row("summary", "Steam"),
        row("body", &body),
    ]))
}

/// Handle events until the compositor hangs up (false), or the first toast with `once` (true).
fn follow(socket: UnixStream, dry_run: bool, once: bool) -> io::Result<bool> {
    let mut events = BufReader::new(socket);
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut events)
            .take(LINE_LIMIT)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(false);
        }
        BUSY.store(true, SeqCst);
        let handled = handle(&String::from_utf8_lossy(&line), dry_run).is_some();
        BUSY.store(false, SeqCst);
        if STOP.load(SeqCst) || (handled && once) {
            return Ok(true);
        }
    }
}

fn main(args: &[String]) -> i32 {
    let usage_error = |message: String| {
        eprintln!("{USAGE}mios-steam-notify-bridge: error: {message}");
        2
    };
    let (mut event, mut dry_run, mut once) = (None, false, false);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                support::quiet_pipe();
                print!("{USAGE}{HELP}");
                return 0;
            }
            "--dry-run" => dry_run = true,
            "--once" => once = true,
            "--test-event" => match rest.next().filter(|value| !value.starts_with('-')) {
                Some(value) => event = Some(value.as_str()),
                None => return usage_error("argument --test-event: expected one argument".into()),
            },
            other => match other.strip_prefix("--test-event=") {
                Some(value) => event = Some(value),
                None => return usage_error(format!("unrecognized arguments: {other}")),
            },
        }
    }
    if let Some(event) = event.filter(|event| !event.is_empty()) {
        support::quiet_pipe();
        let result = handle(event, dry_run);
        let code = i32::from(result.is_none());
        let missed = || Json::Dict(vec![("intercepted".into(), Json::Bool(false))]);
        println!("{}", result.unwrap_or_else(missed).dumps(false, true));
        return code;
    }

    let stop = on_stop as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: on_stop only touches atomics and calls _exit.
    unsafe {
        libc::signal(libc::SIGINT, stop);
        libc::signal(libc::SIGTERM, stop);
    }
    loop {
        let ended = find_socket()
            .ok_or_else(|| ErrorKind::NotFound.into())
            .and_then(UnixStream::connect)
            .and_then(|socket| follow(socket, dry_run, once));
        match ended {
            Ok(true) => return 0,
            Ok(false) => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) => {}
            Err(error) => eprintln!("Bridge socket error: {error}"),
        }
        sleep(RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn steam_toasts_are_recognised_read_and_closed() {
        const EVENT: &str = "openwindow>>55a8e1b20,1,steam,notificationtoasts_48_desktop";
        assert_eq!(
            toast(EVENT),
            Some(["55a8e1b20", "steam", "notificationtoasts_48_desktop"])
        );
        assert_eq!(
            toast(" openwindow>>0x5 , 1 , STEAM , NotificationToasts_1,a \n"),
            Some(["0x5", "STEAM", "NotificationToasts_1,a"])
        );
        for line in [
            "openwindow>>123,1,alacritty,Terminal",
            "openwindow>>123,1,mpv,notificationtoasts_1",
            "openwindow>>987654,1,steam,Steam Library",
            "openwindow>>1,1,steam",
            "closewindow>>1,1,steam,notificationtoasts_1",
        ] {
            assert_eq!(toast(line), None, "{line}");
        }

        let clients = r#"[{"address":"0x1","title":"other"},
            {"address":"0x55A8E1B20","title":"Ann is playing é","initialTitle":"notificationtoasts_48_desktop"},
            {"address":"0x2","title":"A","initialTitle":"B"},
            {"address":"0x3","title":"notificationtoasts_3","initialTitle":""}]"#;
        for (clients, address, expected) in [
            (clients, "55a8e1b20", Some("Ann is playing é")),
            (clients, "0x2", Some("B")),
            (clients, "3", None),
            (clients, "4", None),
            ("{bad", "2", None),
        ] {
            let found = body(clients.as_bytes(), address);
            assert_eq!(found.as_deref(), expected, "{address}");
        }

        for address in ["55a8e1b20", "0x55a8e1b20"] {
            assert_eq!(
                close_request(address).unwrap(),
                r#"hl.dsp.window.close({window = "address:0x55a8e1b20"})"#
            );
        }
        for address in ["", "0x", "0X1", r#"1"})os.exit()"#] {
            assert_eq!(
                close_request(address).unwrap_err().to_string(),
                format!("not a window address: {address:?}")
            );
        }

        // With `once` the first toast ends the stream; without it, only the hang-up does.
        for once in [true, false] {
            let (mut compositor, bridge) = UnixStream::pair().unwrap();
            compositor.write_all(b"workspace>>\xff\n").unwrap();
            compositor.write_all(EVENT.as_bytes()).unwrap();
            drop(compositor);
            assert_eq!(follow(bridge, true, once).unwrap(), once);
        }
    }
}
