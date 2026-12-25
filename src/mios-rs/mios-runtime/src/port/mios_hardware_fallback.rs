// AI-hint: Detects degraded network, audio and display hardware, activates a fallback NIC or PipeWire null sink, and alerts the operator.
// AI-related: usr/libexec/mios/mios-hardware-fallback, usr/lib/systemd/user/mios-hardware-fallback.service

use crate::support::{quiet_pipe, run, Json, Outcome};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, mem, ptr};

pub const TOOLS: &[crate::Tool] = &[("mios-hardware-fallback", main)];

const PROG: &str = "mios-hardware-fallback";
const SINK: &str = "mios-null-sink";
const COMMANDS: [&str; 3] = ["evaluate", "status", "daemon"];
const COMMANDS_HELP: &str = "
Automated network and audio fallback manager with operator desktop alert daemon.

positional arguments:
  {evaluate,status,daemon}
                        Available subcommands
    evaluate            Evaluate hardware state and apply fallbacks
    status              Print current active fallback states
    daemon              Run background evaluation loop daemon
";
const OPTIONS_HELP: &str = "
options:
  -h, --help            show this help message and exit
  --mock                Run with mock hardware degradation fixtures
  --dry-run             Simulate fallback actions without changing state
  -v, --verbose         Enable verbose diagnostic logging
  --degrade-log DEGRADE_LOG
                        Path to hardware degradation log
  --state-file STATE_FILE
                        Path to fallback state JSON file
  --notif-log NOTIF_LOG
                        Path to notification recording log
  --json                Output status or evaluation in JSON format
";
const INTERVAL_HELP: &str =
    "  --interval INTERVAL   Evaluation cycle interval in seconds (default: 10)\n";

struct Manager {
    degrade_log: String,
    state_file: String,
    notif_log: String,
    mock: bool,
    dry_run: bool,
    verbose: bool,
    json: bool,
    interval: i64,
}

fn setting(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

fn default_degrade_log() -> String {
    setting(
        "MIOS_HARDWARE_DEGRADE_LOG",
        "/var/log/mios-hardware-degrade.log",
    )
}

impl Default for Manager {
    fn default() -> Self {
        let state = "/tmp/mios-hardware-fallback-state.json";
        let notifications = "/tmp/mios-hardware-fallback-notifications.log";
        Manager {
            degrade_log: default_degrade_log(),
            state_file: setting("MIOS_FALLBACK_STATE_FILE", state),
            notif_log: setting("MIOS_FALLBACK_NOTIF_LOG", notifications),
            mock: false,
            dry_run: false,
            verbose: false,
            json: false,
            interval: 10,
        }
    }
}

/// A failed write to stderr must not stop a fallback from being applied.
macro_rules! log {
    ($level:literal, $($message:tt)*) => {{
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
        let message = format_args!($($message)*);
        let _ = writeln!(std::io::stderr(), "{now} [{}] {PROG}: {message}", $level);
    }};
}
macro_rules! debug {
    ($manager:expr, $($message:tt)*) => {
        if $manager.verbose {
            log!("DEBUG", $($message)*);
        }
    };
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn object<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

/// The table under `key`, empty when absent; any other shape is an error.
fn table(parent: &Json, key: &str) -> Outcome<Json> {
    match parent.get(key) {
        None => Ok(object([])),
        Some(value @ Json::Dict(_)) => Ok(value.clone()),
        Some(_) => Err(format!("'{key}' is not an object").into()),
    }
}

/// `str(row.get(key, default))`
fn show(row: &Json, key: &str, default: &str) -> String {
    match row.get(key) {
        None => default.into(),
        Some(Json::Str(value)) => value.clone(),
        Some(Json::Null) => "None".into(),
        Some(Json::Bool(value)) => if *value { "True" } else { "False" }.into(),
        Some(value) => value.dumps(false, true),
    }
}

fn active(row: &Json) -> bool {
    row.get("fallback_active") == Some(&Json::Bool(true))
}

fn now_iso() -> Json {
    text(
        &chrono::Utc::now()
            .format("%Y-%m-%dT%H:%M:%S%.6f+00:00")
            .to_string(),
    )
}

fn which(name: &str) -> Option<String> {
    let path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|file| {
            fs::metadata(file).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .and_then(|file| file.into_os_string().into_string().ok())
}

fn make_parent(path: &Path) -> std::io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)
}

fn names(dir: &Path) -> std::io::Result<Vec<String>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    fs::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// Each probe answers (healthy, details).
fn probe_network(root: &Path) -> std::io::Result<(bool, String)> {
    let dir = root.join("sys/class/net");
    let (mut up, mut down) = (Vec::new(), Vec::new());
    for name in names(&dir)? {
        if name == "lo" || name.starts_with("wg") {
            continue;
        }
        let file = dir.join(&name).join("operstate");
        let live = file.exists()
            && matches!(
                fs::read_to_string(file)?.trim().to_lowercase().as_str(),
                "up" | "unknown"
            );
        if live { &mut up } else { &mut down }.push(name);
    }
    if up.is_empty() {
        let down: Vec<_> = down.iter().map(|name| format!("'{name}'")).collect();
        let down = down.join(", ");
        return Ok((
            false,
            format!("No active network interfaces detected (down: [{down}])"),
        ));
    }
    Ok((
        true,
        format!("Active network interfaces: {}", up.join(", ")),
    ))
}

fn probe_audio(root: &Path) -> std::io::Result<(bool, String)> {
    let file = root.join("proc/asound/cards");
    if !file.exists() {
        let details =
            "/proc/asound/cards does not exist (ALSA driver missing or uninitialized)".into();
        return Ok((false, details));
    }
    let cards = fs::read_to_string(file)?;
    Ok(match cards.trim().lines().next() {
        Some(first) if !cards.to_lowercase().contains("no soundcards") => {
            (true, format!("ALSA cards detected: {first}"))
        }
        _ => (false, "No soundcards found in /proc/asound/cards".into()),
    })
}

fn probe_display(root: &Path) -> std::io::Result<(bool, String)> {
    let mut cards = names(&root.join("dev/dri"))?;
    cards.retain(|name| name.starts_with("card"));
    Ok(if cards.is_empty() {
        (false, "No DRM card nodes in /dev/dri".into())
    } else {
        (true, format!("DRM card nodes: {}", cards.join(", ")))
    })
}

fn probe_live(root: &Path) -> Json {
    let settle = |label: &str, probe: std::io::Result<(bool, String)>| {
        probe.unwrap_or_else(|error| (false, format!("{label} probe failed: {error}")))
    };
    hardware_state(
        settle("Network", probe_network(root)),
        settle("Audio", probe_audio(root)),
        settle("Display", probe_display(root)),
    )
}

fn hardware_state(network: (bool, String), audio: (bool, String), display: (bool, String)) -> Json {
    let nominal = network.0 && audio.0 && display.0;
    let row = |(healthy, details): (bool, String)| {
        let status = if healthy { "healthy" } else { "degraded" };
        object([("status", text(status)), ("details", Json::Str(details))])
    };
    object([
        (
            "overall_status",
            text(if nominal { "nominal" } else { "degraded" }),
        ),
        (
            "subsystems",
            object([
                ("network", row(network)),
                ("audio", row(audio)),
                ("display", row(display)),
            ]),
        ),
    ])
}

/// USB tethering first, then secondary Ethernet, then the rest in directory order.
fn alternatives(root: &Path) -> Outcome<Vec<String>> {
    let mut found = names(&root.join("sys/class/net"))?;
    found.retain(|n| n != "lo" && !n.starts_with("wg") && !n.starts_with("veth"));
    found.sort_by_key(|n| {
        if ["usb", "rndis", "enx"].iter().any(|p| n.starts_with(p)) {
            0
        } else if n.starts_with("eth1") || n.contains("enp") {
            1
        } else {
            2
        }
    });
    Ok(found)
}

fn write_sink_conf() -> Outcome<PathBuf> {
    let file = env::home_dir()
        .ok_or("no home directory")?
        .join(".config/pipewire/pipewire.conf.d/99-fallback-null-sink.conf");
    make_parent(&file)?;
    let conf = format!(
        r#"# AI-hint: MiOS fallback null-sink configuration.
context.objects = [
    {{ factory = adapter
      args = {{
          factory.name = support.null-audio-sink
          node.name = "{SINK}"
          node.description = "MiOS Fallback Null Sink"
          media.class = Audio/Sink
          object.linger = true
      }}
    }}
]
"#
    );
    fs::write(&file, conf)?;
    Ok(file)
}

impl Manager {
    fn simulated(&self) -> bool {
        self.mock || self.dry_run
    }

    /// The newest log line that carries a usable JSON payload.
    fn read_degrade_log(&self) -> Option<Json> {
        if !Path::new(&self.degrade_log).is_file() {
            debug!(
                self,
                "Degrade log file '{}' does not exist", self.degrade_log
            );
            return None;
        }
        match fs::read(&self.degrade_log) {
            Ok(bytes) => String::from_utf8_lossy(&bytes)
                .rsplit(['\n', '\r'])
                .filter_map(|line| Json::parse(line.split_once('|')?.1.trim()).ok())
                .find(|data| data.get("subsystems").is_some()),
            Err(error) => {
                log!(
                    "WARNING",
                    "Failed parsing degrade log '{}': {error}",
                    self.degrade_log
                );
                None
            }
        }
    }

    fn assess(&self) -> Json {
        let mocked = self.mock
            && (self.degrade_log == default_degrade_log()
                || !Path::new(&self.degrade_log).is_file());
        if mocked {
            debug!(
                self,
                "Mock mode active: using simulated peripheral degradation"
            );
        } else if let Some(state) = self.read_degrade_log() {
            debug!(self, "Read hardware state from log '{}'", self.degrade_log);
            return state;
        } else {
            debug!(self, "Probing live system devices");
        }
        if self.mock {
            return hardware_state(
                (
                    false,
                    "Mock live probe: primary network controller down".into(),
                ),
                (false, "Mock live probe: no soundcards detected".into()),
                (true, "Mock live probe: DRM card0 present".into()),
            );
        }
        probe_live(Path::new("/"))
    }

    fn network_fallback(&self, details: Json) -> Outcome<Json> {
        let found = if self.mock {
            ["usb0", "eth1", "enp0s8"].map(String::from).into()
        } else {
            alternatives(Path::new("/"))?
        };
        let chosen = found.first().map_or("usb0", String::as_str);
        log!(
            "INFO",
            "Applying network fallback: attempting activation of alternative interface '{chosen}'"
        );
        let (command, success) = if self.simulated() {
            (format!("[DRY-RUN/MOCK] ip link set {chosen} up"), true)
        } else if let Some(nmcli) = which("nmcli") {
            let done = run(&[&nmcli, "device", "connect", chosen], None, None)?;
            (format!("nmcli device connect {chosen}"), done.code == 0)
        } else if let Some(ip) = which("ip") {
            let done = run(&[&ip, "link", "set", chosen, "up"], None, None)?;
            (format!("ip link set {chosen} up"), done.code == 0)
        } else {
            ("manual fallback binding".into(), true)
        };
        Ok(object([
            ("fallback_active", Json::Bool(true)),
            ("chosen_interface", text(chosen)),
            (
                "alternative_candidates",
                Json::List(found.iter().map(|name| text(name)).collect()),
            ),
            ("activation_success", Json::Bool(success)),
            ("command", Json::Str(command)),
            ("details", details),
        ]))
    }

    fn audio_fallback(&self, details: Json) -> Outcome<Json> {
        log!(
            "INFO",
            "Applying audio fallback: loading PipeWire null-sink '{SINK}'"
        );
        let method = if self.simulated() {
            "[DRY-RUN/MOCK] PipeWire null-sink bound".into()
        } else {
            let mut loaded = None;
            if let Some(pactl) = which("pactl") {
                let name = format!("sink_name={SINK}");
                let label = r#"sink_properties=device.description="MiOS_Fallback_Null_Sink""#;
                let argv = [&pactl, "load-module", "module-null-sink", &name, label];
                loaded = (run(&argv, None, None)?.code == 0).then_some("pactl_module_null_sink");
            } else if let Some(pw_cli) = which("pw-cli") {
                let node = format!(
                    "{{ factory.name=support.null-audio-sink node.name={SINK} media.class=Audio/Sink object.linger=true }}"
                );
                let argv = [&pw_cli, "create-node", "adapter", &node];
                loaded = (run(&argv, None, None)?.code == 0).then_some("pw_cli_create_node");
            }
            match (write_sink_conf(), loaded) {
                (Ok(file), _) => format!("dropin_conf:{}", file.display()),
                (Err(_), Some(method)) => method.into(),
                (Err(error), None) => {
                    log!("WARNING", "Could not write PipeWire dropin: {error}");
                    "pipewire_conf_dropin".into()
                }
            }
        };
        Ok(object([
            ("fallback_active", Json::Bool(true)),
            ("sink_name", text(SINK)),
            ("method", Json::Str(method)),
            ("sink_loaded", Json::Bool(true)),
            ("details", details),
        ]))
    }

    fn notify(&self, argv: &[&str]) -> bool {
        match run(argv, None, Some(Duration::from_secs(5))) {
            Ok(done) if !done.timed_out => return done.code == 0,
            Ok(_) => debug!(self, "{} timed out", argv[0]),
            Err(error) => debug!(self, "{} failed: {error}", argv[0]),
        }
        false
    }

    fn deliver(&self, summary: &str, body: &str, urgency: &str) -> &'static str {
        if self.simulated() {
            return "mock_dispatcher";
        }
        let app = "MiOS Hardware Fallback";
        let icon = "dialog-warning";
        let set = |key| env::var_os(key).is_some_and(|value| !value.is_empty());
        let bus = set("DBUS_SESSION_BUS_ADDRESS");
        if bus || set("DISPLAY") || set("WAYLAND_DISPLAY") {
            if let Some(send) = which("notify-send") {
                if self.notify(&[&send, "-u", urgency, "-a", app, "-i", icon, summary, body]) {
                    return "notify-send";
                }
            }
        }
        if bus && which("gdbus").is_some() {
            #[rustfmt::skip]
            let argv = [
                "gdbus", "call", "--session",
                "--dest", "org.freedesktop.Notifications",
                "--object-path", "/org/freedesktop/Notifications",
                "--method", "org.freedesktop.Notifications.Notify",
                app, "0", icon, summary, body, "[]", "{}", "5000",
            ];
            if self.notify(&argv) {
                return "gdbus";
            }
        }
        "log"
    }

    fn alert(&self, summary: &str, body: &str, urgency: &str) {
        let timestamp = now_iso();
        log!(
            "WARNING",
            "DESKTOP ALERT: [{}] {summary} -- {body}",
            urgency.to_uppercase(),
        );
        let entry = object([
            ("timestamp", timestamp),
            ("summary", text(summary)),
            ("body", text(body)),
            ("urgency", text(urgency)),
            ("dispatched_via", text(self.deliver(summary, body, urgency))),
        ]);
        let path = Path::new(&self.notif_log);
        let written = make_parent(path)
            .and_then(|()| fs::OpenOptions::new().append(true).create(true).open(path))
            .and_then(|mut file| file.write_all((entry.dumps(false, true) + "\n").as_bytes()));
        if let Err(error) = written {
            log!(
                "WARNING",
                "Could not write notification to '{}': {error}",
                self.notif_log
            );
        }
    }

    fn evaluate(&self) -> Outcome<Json> {
        let timestamp = now_iso();
        let state = self.assess();
        let subsystems = table(&state, "subsystems")?;
        let network = table(&subsystems, "network")?;
        let audio = table(&subsystems, "audio")?;
        let display = table(&subsystems, "display")?;
        let degraded = |row: &Json| row.get("status").and_then(Json::as_str) == Some("degraded");
        let details =
            |row: &Json, default| row.get("details").cloned().unwrap_or_else(|| text(default));
        let idle = |row: &Json, default| {
            object([
                ("fallback_active", Json::Bool(false)),
                ("message", details(row, default)),
            ])
        };
        let mut alerts = Vec::new();
        let mut alert = |summary: &str, body: &str, urgency| {
            self.alert(summary, body, urgency);
            alerts.push(text(summary));
        };

        let network_result = if degraded(&network) {
            let done =
                self.network_fallback(details(&network, "Primary interface down or absent"))?;
            let body = format!(
                "Primary network controller is down or unavailable. Activated fallback interface '{}'. \
                 Remediation: Verify physical link, antenna, or install firmware (linux-firmware).",
                show(&done, "chosen_interface", "")
            );
            alert("MiOS Hardware Alert: Network Degraded", &body, "critical");
            done
        } else {
            idle(&network, "Network operational")
        };
        let audio_result = if degraded(&audio) {
            let done =
                self.audio_fallback(details(&audio, "ALSA soundcard absent or uninitialized"))?;
            let body = format!(
                "No physical soundcard detected. Bound PipeWire null-sink '{SINK}' to prevent media \
                 applications from freezing. Remediation: Verify ALSA/SOF audio DSP firmware (alsa-sof-firmware)."
            );
            alert("MiOS Hardware Alert: Audio Degraded", &body, "normal");
            done
        } else {
            idle(&audio, "Audio operational")
        };
        let display_result = if degraded(&display) {
            let body = "DRM GPU card endpoint not detected; operating in headless mode. \
                        Remediation: Verify GPU passthrough (VFIO) or kernel DRM drivers.";
            alert("MiOS Hardware Alert: Display Degraded", body, "low");
            object([
                ("fallback_active", Json::Bool(true)),
                ("mode", text("headless_rendering")),
                ("details", details(&display, "DRM card missing")),
            ])
        } else {
            idle(&display, "Display operational")
        };

        let overall = state.get("overall_status").cloned();
        let result = object([
            ("timestamp", timestamp),
            ("overall_status", overall.unwrap_or_else(|| text("nominal"))),
            // A missing display only changes the rendering mode; it does not count as a fallback.
            (
                "fallbacks_applied",
                Json::Bool(active(&network_result) || active(&audio_result)),
            ),
            ("network_fallback", network_result),
            ("audio_fallback", audio_result),
            ("display_fallback", display_result),
            ("alerts_dispatched", Json::List(alerts)),
        ]);
        if !self.dry_run {
            let path = Path::new(&self.state_file);
            let body = result.pretty(2, false, true) + "\n";
            match make_parent(path).and_then(|()| fs::write(path, body)) {
                Ok(()) => debug!(self, "Wrote fallback state to '{}'", self.state_file),
                Err(error) => log!(
                    "WARNING",
                    "Failed writing state file '{}': {error}",
                    self.state_file
                ),
            }
        }
        Ok(result)
    }

    fn status(&self) -> Outcome<Json> {
        if Path::new(&self.state_file).is_file() {
            let saved = fs::read_to_string(&self.state_file).map_err(Into::into);
            match saved.and_then(|body| Json::parse(&body)) {
                Ok(state) => return Ok(state),
                Err(error) => debug!(self, "Failed reading state file: {error}"),
            }
        }
        self.evaluate()
    }

    fn daemon(&self) -> i32 {
        log!(
            "INFO",
            "Starting {PROG} daemon (poll interval: {}s)...",
            self.interval
        );
        let handler: extern "C" fn(libc::c_int) = on_signal;
        // SAFETY: the handler only stores to an atomic.
        unsafe {
            libc::signal(libc::SIGINT, handler as libc::sighandler_t);
            libc::signal(libc::SIGTERM, handler as libc::sighandler_t);
        }
        let interval = Duration::from_secs(self.interval.try_into().unwrap_or(0));
        let signal = loop {
            if let Err(error) = self.evaluate() {
                log!("ERROR", "Error during evaluation cycle: {error}");
            }
            let signal = wait_for_signal(interval);
            if signal != 0 {
                break signal;
            }
        };
        log!(
            "INFO",
            "Shutdown signal received ({signal}). Terminating daemon..."
        );
        log!("INFO", "Daemon cleanly stopped.");
        0
    }
}

static STOP: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_signal(signal: libc::c_int) {
    STOP.store(signal, Ordering::SeqCst);
}

/// Sleep until SIGINT or SIGTERM or the interval's end; 0 means no signal came. The signals are
/// blocked only in here, so commands the evaluation starts do not inherit a blocked mask.
fn wait_for_signal(interval: Duration) -> i32 {
    let start = Instant::now();
    // SAFETY: the set is initialised by sigemptyset, and every pointer outlives its call.
    unsafe {
        let mut set: libc::sigset_t = mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, ptr::null_mut());
        while STOP.load(Ordering::SeqCst) == 0 {
            let left = interval.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            let mut limit: libc::timespec = mem::zeroed();
            limit.tv_sec = left.as_secs() as _;
            limit.tv_nsec = left.subsec_nanos() as _;
            let signal = libc::sigtimedwait(&set, ptr::null_mut(), &limit);
            if signal > 0 {
                on_signal(signal);
            }
        }
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, ptr::null_mut());
    }
    STOP.load(Ordering::SeqCst)
}

fn evaluation_report(result: &Json) -> Outcome<String> {
    let applied = result.get("fallbacks_applied") == Some(&Json::Bool(true));
    let mut out = format!(
        "Hardware Status: {} | Fallbacks: {}\n",
        show(result, "overall_status", "nominal").to_uppercase(),
        if applied { "ACTIVE" } else { "INACTIVE" }
    );
    let network = table(result, "network_fallback")?;
    if active(&network) {
        let chosen = show(&network, "chosen_interface", "unknown");
        out += &format!("  [!] Network Fallback Active: auto-activated '{chosen}'\n");
    }
    if active(&table(result, "audio_fallback")?) {
        out += &format!("  [!] Audio Fallback Active: PipeWire null-sink '{SINK}' loaded\n");
    }
    if active(&table(result, "display_fallback")?) {
        out += "  [!] Display Fallback Active: headless rendering fallback\n";
    }
    if !applied {
        out += "  [*] All monitored hardware components are nominal. No fallback required.\n";
    }
    Ok(out)
}

fn status_report(state: &Json) -> Outcome<String> {
    if !matches!(state, Json::Dict(_)) {
        return Err("the saved state is not an object".into());
    }
    let mut out = format!(
        "=== MiOS Hardware Fallback Manager Status ===\nEvaluated At:     {}\nHardware State:   {}\nFallbacks Active: {}\n",
        show(state, "timestamp", "unknown"),
        show(state, "overall_status", "nominal").to_uppercase(),
        show(state, "fallbacks_applied", "False"),
    );
    #[rustfmt::skip]
    let rows = [
        ("Network:", "network_fallback", "Fallback NIC: ", "chosen_interface", "None"),
        ("Audio:  ", "audio_fallback", "PipeWire Null Sink: ", "sink_name", "None"),
        ("Display:", "display_fallback", "", "mode", "headless"),
    ];
    for (label, key, note, field, default) in rows {
        let row = table(state, key)?;
        out += &if active(&row) {
            format!("  {label} ACTIVE ({note}{})\n", show(&row, field, default))
        } else {
            format!("  {label} Nominal ({})\n", show(&row, "message", "OK"))
        };
    }
    let alerts = match state.get("alerts_dispatched") {
        Some(Json::List(alerts)) => alerts.as_slice(),
        _ => &[],
    };
    out += &format!("Alerts Dispatched: {}\n", alerts.len());
    for alert in alerts {
        out += &format!("  - {}\n", alert.as_str().unwrap_or_default());
    }
    Ok(out)
}

fn usage(command: &str) -> String {
    let head = format!("usage: {} ", format!("{PROG} {command}").trim_end());
    let indent = format!("\n{}", " ".repeat(head.len()));
    let mut lines = vec![
        "[-h] [--mock] [--dry-run] [-v]",
        "[--degrade-log DEGRADE_LOG]",
        "[--state-file STATE_FILE]",
        "[--notif-log NOTIF_LOG] [--json]",
    ];
    match command {
        "" => lines.push("{evaluate,status,daemon} ..."),
        "daemon" => lines.push("[--interval INTERVAL]"),
        _ => {}
    }
    head + &lines.join(&indent) + "\n"
}

/// Print the help; the status is 0.
fn help(command: &str) -> i32 {
    let (commands, interval) = match command {
        "" => (COMMANDS_HELP, ""),
        "daemon" => ("", INTERVAL_HELP),
        _ => ("", ""),
    };
    quiet_pipe();
    print!("{}{commands}{OPTIONS_HELP}{interval}", usage(command));
    0
}

fn refuse(command: &str, message: String) -> i32 {
    let prog = format!("{PROG} {command}");
    let prog = prog.trim_end();
    let _ = writeln!(
        std::io::stderr(),
        "{}{prog}: error: {message}",
        usage(command)
    );
    2
}

/// Parse the options of `command` (empty before the subcommand); Err is the exit status.
/// Options given before the subcommand are checked and then dropped, as the argparse version did.
fn parse(
    command: &'static str,
    args: &[String],
    unknown: &mut Vec<String>,
) -> Result<(&'static str, Manager), i32> {
    let mut manager = Manager::default();
    let positional = |arg: &str| {
        !arg.starts_with('-')
            || arg.len() == 1
            || arg[1..].starts_with(|c: char| c.is_ascii_digit())
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        match arg.as_str() {
            "-h" | "--help" => return Err(help(command)),
            "--mock" => manager.mock = true,
            "--dry-run" => manager.dry_run = true,
            "-v" | "--verbose" => manager.verbose = true,
            "--json" => manager.json = true,
            _ if matches!(name, "--degrade-log" | "--state-file" | "--notif-log")
                || (name == "--interval" && command == "daemon") =>
            {
                let next = || rest.next().filter(|value| positional(value)).cloned();
                let Some(value) = inline.or_else(next) else {
                    let message = format!("argument {name}: expected one argument");
                    return Err(refuse(command, message));
                };
                match name {
                    "--degrade-log" => manager.degrade_log = value,
                    "--state-file" => manager.state_file = value,
                    "--notif-log" => manager.notif_log = value,
                    _ => {
                        manager.interval = value.trim().parse().map_err(|_| {
                            let problem = format!("invalid int value: '{value}'");
                            refuse(command, format!("argument --interval: {problem}"))
                        })?
                    }
                }
            }
            _ if command.is_empty() && positional(arg) => {
                if let Some(command) = COMMANDS.into_iter().find(|known| known == arg) {
                    return parse(command, rest.as_slice(), unknown);
                }
                let choices = "(choose from 'evaluate', 'status', 'daemon')";
                let message = format!("argument subcommand: invalid choice: '{arg}' {choices}");
                return Err(refuse("", message));
            }
            _ => unknown.push(arg.clone()),
        }
    }
    if !unknown.is_empty() {
        let message = format!("unrecognized arguments: {}", unknown.join(" "));
        return Err(refuse("", message));
    }
    Ok((command, manager))
}

fn main(args: &[String]) -> i32 {
    let (command, manager) = match parse("", args, &mut Vec::new()) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let (result, report): (_, fn(&Json) -> Outcome<String>) = match command {
        "evaluate" => (manager.evaluate(), evaluation_report),
        "status" => (manager.status(), status_report),
        "daemon" => return manager.daemon(),
        _ => return help(""),
    };
    let output = result.and_then(|value| {
        if manager.json {
            Ok(value.pretty(2, false, true) + "\n")
        } else {
            report(&value)
        }
    });
    match output {
        Ok(output) => {
            quiet_pipe();
            print!("{output}");
            0
        }
        Err(error) => {
            log!("ERROR", "{error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degraded_hardware_is_found_reported_and_given_a_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let path = |name: &str| root.join(name).to_string_lossy().into_owned();
        let manager = Manager {
            degrade_log: path("degrade.log"),
            state_file: path("state/s.json"),
            notif_log: path("log/n.log"),
            mock: true,
            ..Manager::default()
        };

        let result = manager.evaluate().unwrap();
        let state = fs::read_to_string(&manager.state_file).unwrap();
        let (_, tail) = state.split_once("+00:00\",\n").unwrap();
        assert_eq!(
            tail,
            r#"  "overall_status": "degraded",
  "fallbacks_applied": true,
  "network_fallback": {
    "fallback_active": true,
    "chosen_interface": "usb0",
    "alternative_candidates": [
      "usb0",
      "eth1",
      "enp0s8"
    ],
    "activation_success": true,
    "command": "[DRY-RUN/MOCK] ip link set usb0 up",
    "details": "Mock live probe: primary network controller down"
  },
  "audio_fallback": {
    "fallback_active": true,
    "sink_name": "mios-null-sink",
    "method": "[DRY-RUN/MOCK] PipeWire null-sink bound",
    "sink_loaded": true,
    "details": "Mock live probe: no soundcards detected"
  },
  "display_fallback": {
    "fallback_active": false,
    "message": "Mock live probe: DRM card0 present"
  },
  "alerts_dispatched": [
    "MiOS Hardware Alert: Network Degraded",
    "MiOS Hardware Alert: Audio Degraded"
  ]
}
"#
        );
        let alerts = fs::read_to_string(&manager.notif_log).unwrap();
        let (_, second) = alerts.lines().nth(1).unwrap().split_once("+00:00").unwrap();
        assert_eq!(
            second,
            r#"", "summary": "MiOS Hardware Alert: Audio Degraded", "body": "No physical soundcard detected. Bound PipeWire null-sink 'mios-null-sink' to prevent media applications from freezing. Remediation: Verify ALSA/SOF audio DSP firmware (alsa-sof-firmware).", "urgency": "normal", "dispatched_via": "mock_dispatcher"}"#
        );
        let status = status_report(&manager.status().unwrap()).unwrap();
        assert_eq!(status, status_report(&result).unwrap());
        assert!(status.ends_with(
            "Hardware State:   DEGRADED
Fallbacks Active: True
  Network: ACTIVE (Fallback NIC: usb0)
  Audio:   ACTIVE (PipeWire Null Sink: mios-null-sink)
  Display: Nominal (Mock live probe: DRM card0 present)
Alerts Dispatched: 2
  - MiOS Hardware Alert: Network Degraded
  - MiOS Hardware Alert: Audio Degraded
"
        ));

        // Only what the log calls degraded gets a fallback and an alert.
        for (broken, other, urgency, firmware) in [
            ("network", "audio", "critical", "linux-firmware"),
            ("audio", "network", "normal", "alsa-sof-firmware"),
        ] {
            fs::remove_file(&manager.notif_log).unwrap();
            let log = format!(
                "x | {{\"overall_status\": \"degraded\", \"subsystems\": {{\"{broken}\": {{\"status\": \"degraded\"}}, \"{other}\": {{\"status\": \"healthy\"}}}}}}\n"
            );
            fs::write(&manager.degrade_log, log).unwrap();
            manager.evaluate().unwrap();
            let state = Json::parse(&fs::read_to_string(&manager.state_file).unwrap()).unwrap();
            assert_eq!(show(&state, "overall_status", ""), "degraded");
            assert_eq!(state.get("fallbacks_applied"), Some(&Json::Bool(true)));
            let applied = |name| active(&table(&state, &format!("{name}_fallback")).unwrap());
            assert!(applied(broken) && !applied(other), "{broken}");
            let sent = fs::read_to_string(&manager.notif_log).unwrap();
            assert_eq!(sent.lines().count(), 1, "{sent}");
            let sent = Json::parse(&sent).unwrap();
            assert_eq!(show(&sent, "urgency", ""), urgency);
            assert!(show(&sent, "body", "").contains(firmware), "{broken}");
        }

        // The newest usable log line wins, and one of a wrong shape is refused.
        fs::remove_file(&manager.notif_log).unwrap();
        let log = "old | {\"subsystems\": {\"network\": {\"status\": \"degraded\"}}}\n\
                   new | {\"overall_status\": \"nominal\", \"subsystems\": {}}\n\
                   other | {\"event\": 1}\ncut | {\"subsys\rno separator\r";
        fs::write(&manager.degrade_log, log).unwrap();
        assert_eq!(
            evaluation_report(&manager.evaluate().unwrap()).unwrap(),
            "Hardware Status: NOMINAL | Fallbacks: INACTIVE\n  [*] All monitored hardware components are nominal. No fallback required.\n"
        );
        assert!(!Path::new(&manager.notif_log).exists());
        fs::write(&manager.degrade_log, "x | {\"subsystems\": []}\n").unwrap();
        let error = manager.evaluate().unwrap_err().to_string();
        assert_eq!(error, "'subsystems' is not an object");

        // The live probe, on kernel files below `root`; each row writes one file.
        #[rustfmt::skip]
        let rows = [
            ("sys/class/net/lo/operstate", "unknown", "network", "degraded", "No active network interfaces detected (down: [])"),
            ("sys/class/net/wg0/operstate", "up", "network", "degraded", "No active network interfaces detected (down: [])"),
            ("sys/class/net/eth0/operstate", "down", "network", "degraded", "No active network interfaces detected (down: ['eth0'])"),
            ("sys/class/net/eth0/operstate", "up\n", "network", "healthy", "Active network interfaces: eth0"),
            ("proc/asound/cards", "--- no soundcards ---\n", "audio", "degraded", "No soundcards found in /proc/asound/cards"),
            ("proc/asound/cards", " 0 [PCH ]: HDA\n   more\n", "audio", "healthy", "ALSA cards detected: 0 [PCH ]: HDA"),
            ("dev/null", "", "display", "degraded", "No DRM card nodes in /dev/dri"),
        ];
        for (file, content, name, status, details) in rows {
            let file = root.join(file);
            make_parent(&file).unwrap();
            fs::write(&file, content).unwrap();
            let row = table(&table(&probe_live(root), "subsystems").unwrap(), name).unwrap();
            let got = (show(&row, "status", ""), show(&row, "details", ""));
            assert_eq!(got, (status.into(), details.into()), "{file:?} {content:?}");
        }
        for name in ["enp3s0", "enx01", "veth1"] {
            fs::create_dir_all(root.join("sys/class/net").join(name)).unwrap();
        }
        assert_eq!(alternatives(root).unwrap(), ["enx01", "enp3s0", "eth0"]);
    }

    #[test]
    fn arguments_follow_the_old_parser() {
        let parsed = |line: &str| {
            let args: Vec<_> = line.split(' ').map(String::from).collect();
            parse("", &args, &mut Vec::new())
        };
        let (command, manager) =
            parsed("--mock daemon --dry-run --interval=3 --state-file x").unwrap();
        assert_eq!((command, manager.interval), ("daemon", 3));
        assert!(manager.dry_run && !manager.mock && manager.state_file == "x");
        for bad in [
            "bogus",
            "evaluate --bogus",
            "status extra",
            "evaluate --state-file --json",
            "evaluate --interval 3",
            "daemon --interval x",
            "evaluate --dry-run=1",
            "--json=1 status",
        ] {
            assert_eq!(parsed(bad).err(), Some(2), "{bad}");
        }
    }
}
