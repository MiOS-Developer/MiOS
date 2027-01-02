// AI-hint: Watches mains and battery power and, on battery, lowers the CPU preference and pauses background training containers until mains returns.
// AI-related: usr/libexec/mios/hw/powerd.py, usr/lib/systemd/system/mios-powerd.service, src/mios-rs/mios-tests/src/audio_video_gpu/hardware.rs
use crate::support::quiet_pipe;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

pub const TOOLS: &[crate::Tool] = &[("powerd.py", main)];

const STATE_FILE: &str = "/run/mios/powerd_state.json";
const CONTAINERS: &[&str] = &["mios-finetune", "mios-embed-backfill"];
const USAGE: &str = "\
usage: powerd.py [-h] [--status] [--json]
                 [--set-state {ac,dc,battery,AC,DC,BATTERY}] [--mock]
                 [--daemon] [--sysfs-root SYSFS_ROOT]
                 [--state-file STATE_FILE] [--poll-interval POLL_INTERVAL]
                 [--dry-run]
";
const HELP: &str = "
MiOS Power Supply Detector & Battery-Aware AI Inference Downscaler

options:
  -h, --help            show this help message and exit
  --status              Query current power profile and telemetry status
  --json                Emit output in strict JSON format
  --set-state {ac,dc,battery,AC,DC,BATTERY}
                        Manually force power profile transition to AC or
                        DC/battery
  --mock                Run in headless mock mode with synthetic hardware
                        states
  --daemon              Start background monitoring daemon event loop
  --sysfs-root SYSFS_ROOT
                        Root path for sysfs hierarchy (default: /)
  --state-file STATE_FILE
                        Path to state cache JSON file (default:
                        /run/mios/powerd_state.json)
  --poll-interval POLL_INTERVAL
                        Polling interval in seconds (default: 5.0)
  --dry-run             Execute without making physical writes to sysfs or
                        modifying containers
";

/// A failed log write must not stop the daemon, so this is not eprintln!.
fn log(level: &str, text: &str) {
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    let _ = writeln!(std::io::stderr(), "{now} [{level}] {text}");
}

/// The state file, in its key order.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct State {
    power_source: String,
    cpu_epp: String,
    active_model_tier: String,
    paused_containers: Vec<String>,
    battery_pct: i64,
    battery_status: String,
    ac_online: bool,
    governor: String,
    gpu_power_state: String,
    last_transition_ts: f64,
    before_battery: Option<CpuSettings>,
}

/// The TuneD profile, and the CPU EPP and governor in force.
type CpuSettings = [Option<String>; 3];

impl Default for State {
    fn default() -> Self {
        State {
            power_source: "AC".into(),
            cpu_epp: "balance_performance".into(),
            active_model_tier: "heavy".into(),
            paused_containers: Vec::new(),
            battery_pct: 100,
            battery_status: "Full".into(),
            ac_online: true,
            governor: "performance".into(),
            gpu_power_state: "high".into(),
            last_transition_ts: now(),
            before_battery: None,
        }
    }
}

/// Whole microseconds, which survive a JSON round trip unchanged.
fn now() -> f64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.unwrap_or_default().as_micros() as f64 / 1e6
}

/// The state as Python's json.dumps(indent=2) prints it: anything outside ASCII is escaped.
fn json(state: &State) -> serde_json::Result<String> {
    let mut out = String::new();
    for c in serde_json::to_string_pretty(state)?.chars() {
        if c == '\n' || (' '..='~').contains(&c) {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut [0; 2]) {
            out += &format!("\\u{unit:04x}");
        }
    }
    Ok(out)
}

fn read(path: PathBuf) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_owned())
}

/// The names in `dir`, sorted; none when it cannot be read.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names
}

const PODMAN_LIMIT: Duration = Duration::from_secs(5);

/// Whether the command succeeded, and its output; None when it is missing or was killed at `limit`.
/// Only the command itself is waited for: a helper it leaves behind may hold the pipe for ever,
/// which support::run would sit out.
fn finish(argv: &[&str], limit: Duration) -> Option<(bool, Vec<u8>)> {
    let mut child = Command::new(argv[0])
        .args(&argv[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let end = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut pipe = child.stdout.take()?;
    // SAFETY: the descriptor is open and ours; the flag only stops reads from waiting for a helper.
    unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    let mut output = Vec::new();
    let _ = pipe.by_ref().take(1 << 16).read_to_end(&mut output);
    Some((status.success(), output))
}

fn podman(args: &[&str]) -> Option<(bool, Vec<u8>)> {
    finish(&[&["podman"], args].concat(), PODMAN_LIMIT)
}

struct Daemon {
    root: PathBuf,
    state_file: PathBuf,
    mock: bool,
    dry_run: bool,
    interval: f64,
    containers: &'static [&'static str],
    state: State,
}

impl Daemon {
    fn load(&mut self) {
        if self.mock {
            return;
        }
        let saved = fs::read(&self.state_file).ok();
        if let Some(state) = saved.and_then(|bytes| serde_json::from_slice(&bytes).ok()) {
            self.state = state;
        }
    }

    fn save(&self) {
        if self.dry_run {
            return;
        }
        let mut tmp = self.state_file.clone().into_os_string();
        tmp.push(format!(".tmp.{}", std::process::id()));
        let saved = fs::create_dir_all(self.state_file.parent().unwrap_or(Path::new("/")))
            .and_then(|()| Ok(json(&self.state)?))
            .and_then(|text| fs::write(&tmp, text))
            .and_then(|()| fs::rename(&tmp, &self.state_file));
        if let Err(error) = saved {
            let file = self.state_file.display();
            log(
                "WARNING",
                &format!("Failed saving state to {file}: {error}"),
            );
        }
    }

    /// Whether mains is online, and the mean charge and first status of the batteries.
    fn telemetry(&self) -> (bool, i64, String) {
        let base = self.root.join("sys/class/power_supply");
        let (mut found, mut online) = (false, false);
        let (mut charge, mut status) = (Vec::new(), None);
        for name in names(&base) {
            let get = |file: &str| read(base.join(&name).join(file));
            if get("scope").as_deref() == Some("Device") {
                continue; // the battery of a mouse or gamepad does not power the machine
            }
            let kind = get("type").unwrap_or_default().to_lowercase();
            let name = name.to_lowercase();
            if kind == "battery" || name.starts_with("bat") {
                found = true;
                charge.extend(get("capacity").and_then(|text| text.parse::<i32>().ok()));
                status = status.or_else(|| get("status").filter(|text| !text.is_empty()));
            } else if matches!(kind.as_str(), "mains" | "usb" | "adapter")
                || name.starts_with("ac")
                || name.starts_with("adp")
            {
                found = true;
                online |= get("online").as_deref() == Some("1");
            }
        }
        // A desktop or VM lists no supply at all and runs on mains.
        online |= !found;
        let pct = match charge.len() as i64 {
            0 => 100,
            count => charge.iter().map(|pct| i64::from(*pct)).sum::<i64>() / count,
        };
        let status = status.unwrap_or_else(|| {
            match (online, pct) {
                (false, _) => "Discharging",
                (true, 95..) => "Full",
                (true, _) => "Charging",
            }
            .into()
        });
        (online, pct, status)
    }

    fn cpu_settings(&self) -> CpuSettings {
        [
            "etc/tuned/active_profile",
            "sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference",
            "sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
        ]
        .map(|path| read(self.root.join(path)))
    }

    fn set_cpu(&mut self, epp: &str, governor: &str) {
        self.state.cpu_epp = epp.into();
        self.state.governor = governor.into();
        if self.mock {
            return;
        }
        let base = self.root.join("sys/devices/system/cpu");
        for name in names(&base) {
            let number = name.strip_prefix("cpu").unwrap_or_default();
            if !number.starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            let cpu = base.join(&name);
            let preference = [
                "cpufreq/energy_performance_preference",
                "power/energy_performance_preference",
            ]
            .map(|file| cpu.join(file))
            .into_iter()
            .find(|path| path.is_file());
            let scaling = Some(cpu.join("cpufreq/scaling_governor")).filter(|path| path.is_file());
            for (path, value) in [(preference, epp), (scaling, governor)] {
                let Some(path) = path else { continue };
                let shown = path.display();
                if self.dry_run {
                    log("INFO", &format!("[DRY-RUN] Write '{value}' -> {shown}"));
                } else if let Err(error) = fs::write(&path, value) {
                    let text = format!("Failed writing '{value}' to {shown}: {error}");
                    log("WARNING", &text);
                }
            }
        }
    }

    fn set_tier(&mut self, tier: &str) {
        self.state.active_model_tier = tier.into();
        let text = format!("Inference active model tier configured to: {tier}");
        log("INFO", &text);
    }

    /// Every target is recorded, running or not, so that mains power unpauses them all.
    fn pause_containers(&mut self) {
        self.state.paused_containers = self.containers.iter().map(|c| c.to_string()).collect();
        if self.mock || self.dry_run {
            return;
        }
        for name in self.containers {
            let running = podman(&["container", "inspect", "-f", "{{.State.Status}}", name])
                .is_some_and(|(ok, output)| ok && output.trim_ascii() == b"running");
            if running && podman(&["pause", name]).is_some_and(|(ok, _)| ok) {
                log("INFO", &format!("Paused container: {name}"));
            }
        }
    }

    fn unpause_containers(&mut self) {
        let paused = std::mem::take(&mut self.state.paused_containers);
        if self.mock || self.dry_run {
            return;
        }
        for name in paused {
            if podman(&["unpause", &name]).is_some() {
                log("INFO", &format!("Unpaused container: {name}"));
            }
        }
    }

    fn apply(&mut self, source: &str) {
        log("INFO", &format!("Transitioning power profile -> {source}"));
        let battery = source == "BATTERY";
        if battery {
            self.state.before_battery = Some(self.cpu_settings());
            self.set_cpu("power", "powersave");
            self.set_tier("light_3b");
            self.pause_containers();
            if matches!(self.state.battery_status.as_str(), "Full" | "Charging") {
                self.state.battery_status = "Discharging".into();
            }
        } else {
            if let Some(before) = self.state.before_battery.clone() {
                // A power profile chosen while on battery outranks the one saved before it.
                let now = self.cpu_settings();
                let [_, epp, governor] = if before[0] == now[0] { before } else { now };
                let or = |value: Option<String>, default: &str| {
                    value
                        .filter(|text| !text.is_empty())
                        .unwrap_or(default.into())
                };
                self.set_cpu(
                    &or(epp, "balance_performance"),
                    &or(governor, "performance"),
                );
            }
            self.set_tier("heavy");
            self.unpause_containers();
            if self.state.battery_status == "Discharging" {
                self.state.battery_status = "Charging".into();
            }
        }
        self.state.power_source = source.into();
        self.state.ac_online = !battery;
        self.state.gpu_power_state = if battery { "low" } else { "high" }.into();
        self.state.last_transition_ts = now();
        self.save();
    }

    fn poll(&mut self) {
        if !self.mock {
            let (online, pct, status) = self.telemetry();
            self.state.ac_online = online;
            self.state.battery_pct = pct;
            self.state.battery_status = status;
            let source = if online { "AC" } else { "BATTERY" };
            if source != self.state.power_source {
                let old = &self.state.power_source;
                let text = format!("Power supply change detected: {old} -> {source}");
                log("INFO", &text);
                return self.apply(source);
            }
        }
        self.save();
    }

    fn watch(&mut self) {
        let (interval, mock) = (self.interval, python_bool(self.mock));
        let text = format!(
            "Starting mios-powerd daemon loop (poll interval: {interval:.1}s, mock: {mock})"
        );
        log("INFO", &text);
        let pause = libc::timespec {
            tv_sec: interval as _,
            tv_nsec: (interval.fract() * 1e9) as _,
        };
        // The stop signals stay blocked and are taken in the wait, so a transition always completes.
        // SAFETY: a zeroed sigset_t is valid storage for sigemptyset, and every pointer outlives its call.
        let stops = unsafe {
            let mut stops: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut stops);
            libc::sigaddset(&mut stops, libc::SIGINT);
            libc::sigaddset(&mut stops, libc::SIGTERM);
            libc::sigprocmask(libc::SIG_BLOCK, &stops, std::ptr::null_mut());
            stops
        };
        loop {
            self.poll();
            // SAFETY: both pointers are to live, initialised values; a null siginfo is allowed.
            let signal = unsafe { libc::sigtimedwait(&stops, std::ptr::null_mut(), &pause) };
            if signal > 0 {
                let text = format!("Received termination signal ({signal}), exiting...");
                log("INFO", &text);
                break;
            }
        }
        log("INFO", "mios-powerd daemon stopped cleanly.");
    }

    fn report(&self, title: &str, with_supply: bool) -> String {
        let s = &self.state;
        let mut text = format!("{title}\n");
        if with_supply {
            let online = python_bool(s.ac_online);
            text += &format!(
                "  Power Source:        {} (AC Online: {online})\n  Battery:             {}% ({})\n",
                s.power_source, s.battery_pct, s.battery_status
            );
        }
        let paused: Vec<_> = s
            .paused_containers
            .iter()
            .map(|c| format!("'{c}'"))
            .collect();
        text + &format!(
            "  CPU EPP:             {}\n  Scaling Governor:    {}\n  Active Model Tier:   {}\n  \
             Paused Containers:   [{}]\n  GPU Power State:     {}\n",
            s.cpu_epp,
            s.governor,
            s.active_model_tier,
            paused.join(", "),
            s.gpu_power_state
        )
    }
}

fn python_bool(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}

#[derive(Default)]
struct Asked {
    help: bool,
    json: bool,
    watch: bool,
    source: Option<&'static str>,
}

fn parse(args: &[String]) -> Result<(Daemon, Asked), String> {
    let mut asked = Asked::default();
    let mut daemon = Daemon {
        root: "/".into(),
        state_file: STATE_FILE.into(),
        mock: false,
        dry_run: false,
        interval: 5.0,
        containers: CONTAINERS,
        state: State::default(),
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        if let "--set-state" | "--sysfs-root" | "--state-file" | "--poll-interval" = name {
            let value = inline
                .or_else(|| {
                    let next = rest.next()?;
                    (!next.starts_with('-') || next.parse::<f64>().is_ok()).then_some(next)
                })
                .ok_or(format!("argument {name}: expected one argument"))?;
            match name {
                "--sysfs-root" => daemon.root = value.into(),
                "--state-file" => daemon.state_file = value.into(),
                "--poll-interval" => {
                    let bad = |_| format!("argument {name}: invalid float value: '{value}'");
                    daemon.interval = value.trim().parse::<f64>().map_err(bad)?.max(1.0);
                }
                _ => {
                    asked.source = Some(match value {
                        "ac" | "AC" => "AC",
                        "dc" | "DC" | "battery" | "BATTERY" => "BATTERY",
                        _ => {
                            return Err(format!(
                                "argument {name}: invalid choice: '{value}' (choose from \
                                 'ac', 'dc', 'battery', 'AC', 'DC', 'BATTERY')"
                            ))
                        }
                    })
                }
            }
            continue;
        }
        let mut status = false; // the default action, so asking for it changes nothing
        let flag = match name {
            "-h" | "--help" => &mut asked.help,
            "--status" => &mut status,
            "--json" => &mut asked.json,
            "--daemon" => &mut asked.watch,
            "--mock" => &mut daemon.mock,
            "--dry-run" => &mut daemon.dry_run,
            _ => return Err(format!("unrecognized arguments: {arg}")),
        };
        if let Some(value) = inline {
            return Err(format!(
                "argument {name}: ignored explicit argument '{value}'"
            ));
        }
        *flag = true;
        if asked.help {
            break;
        }
    }
    Ok((daemon, asked))
}

fn main(args: &[String]) -> i32 {
    let (mut daemon, asked) = match parse(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{USAGE}powerd.py: error: {error}");
            return 2;
        }
    };
    if asked.help {
        quiet_pipe();
        print!("{USAGE}{HELP}");
        return 0;
    }
    daemon.load();
    let text = if let Some(source) = asked.source {
        daemon.apply(source);
        daemon.report(&format!("Transitioned to {source}:"), false)
    } else if asked.watch {
        daemon.watch();
        return 0;
    } else {
        if !daemon.mock {
            daemon.poll();
        }
        daemon.report("MiOS Hardware Power & AI Downscaler Status:", true)
    };
    quiet_pipe();
    let text = if asked.json {
        json(&daemon.state).map(|json| json + "\n")
    } else {
        Ok(text)
    };
    let mut out = std::io::stdout().lock();
    let shown = text
        .map_err(std::io::Error::from)
        .and_then(|text| out.write_all(text.as_bytes()))
        .and_then(|()| out.flush());
    if let Err(error) = shown {
        log("ERROR", &format!("Powerd command error: {error}"));
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPP: &str = "sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference";
    const GOVERNOR: &str = "sys/devices/system/cpu/cpu0/cpufreq/scaling_governor";
    const PROFILE: &str = "etc/tuned/active_profile";
    const ONLINE: &str = "sys/class/power_supply/ACAD/online";
    const CHARGE: &str = "sys/class/power_supply/BAT0/capacity";
    const STATUS: &str = "sys/class/power_supply/BAT0/status";
    const LAPTOP: [(&str, &str); 8] = [
        ("sys/class/power_supply/ACAD/type", "Mains"),
        (ONLINE, "1"),
        ("sys/class/power_supply/BAT0/type", "Battery"),
        (CHARGE, "85"),
        (STATUS, "Charging"),
        (PROFILE, "mios-host"),
        (EPP, "balance_performance"),
        (GOVERNOR, "schedutil"),
    ];

    fn put(root: &Path, files: &[(&str, &str)]) {
        for (path, value) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{value}\n")).unwrap();
        }
    }

    /// A daemon that starts from the saved state and has no container to touch.
    fn daemon(root: &Path) -> Daemon {
        let args = ["--sysfs-root", root.to_str().unwrap()].map(String::from);
        let mut daemon = parse(&args).unwrap().0;
        daemon.state_file = root.join("run/state.json");
        daemon.containers = &[];
        daemon.load();
        daemon
    }

    #[test]
    fn follows_the_power_supply() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let cpu = || [EPP, GOVERNOR].map(|path| read(root.join(path)).unwrap());
        let (full, saving) = (["balance_performance", "schedutil"], ["power", "powersave"]);

        // Every step is a restarted daemon: it polls, or is told the source.
        put(root, &LAPTOP);
        let unplug = [(ONLINE, "0"), (STATUS, "Discharging"), (CHARGE, "72")];
        let states = [
            ("on mains", &[][..], None, full),
            ("unplugged", &unplug, None, saving),
            ("mains is back", &[(ONLINE, "1")], None, full),
            ("told battery", &[], Some("BATTERY"), saving),
            (
                "a profile chosen on battery stays on mains",
                &[(PROFILE, "mios-host-powersave")],
                Some("AC"),
                saving,
            ),
        ]
        .map(|(case, files, told, want)| {
            put(root, files);
            match told {
                Some(source) => daemon(root).apply(source),
                None => daemon(root).poll(),
            }
            assert_eq!(cpu(), want, "{case}");
            daemon(root).state
        });
        let [_, mut state, ..] = states;
        state.last_transition_ts = 1.5;
        let python = r#"{
  "power_source": "BATTERY",
  "cpu_epp": "power",
  "active_model_tier": "light_3b",
  "paused_containers": [],
  "battery_pct": 72,
  "battery_status": "Discharging",
  "ac_online": false,
  "governor": "powersave",
  "gpu_power_state": "low",
  "last_transition_ts": 1.5,
  "before_battery": [
    "mios-host",
    "balance_performance",
    "schedutil"
  ]
}"#;
        assert_eq!(json(&state).unwrap(), python);
        state.governor = "é😀".into();
        assert!(json(&state).unwrap().contains(r#""\u00e9\ud83d\ude00""#));

        // A dry run changes nothing, and a broken state file means the defaults.
        put(root, &LAPTOP);
        put(root, &[("run/state.json", "{broken")]);
        let mut dry = daemon(root);
        dry.dry_run = true;
        dry.containers = CONTAINERS;
        dry.apply("BATTERY");
        assert_eq!(dry.state.paused_containers, CONTAINERS);
        assert_eq!(cpu(), full);
        assert_eq!(read(root.join("run/state.json")).unwrap(), "{broken");
        assert_eq!(daemon(root).state.power_source, "AC");

        let supply = root.join("sys/class/power_supply");
        for (case, files, gone, want) in [
            (
                "two batteries",
                &[("ACAD/online", "0"), ("BAT1/capacity", "40")][..],
                &[][..],
                (false, 62, "Charging"),
            ),
            (
                "an unreadable charge and no status",
                &[("BAT0/capacity", "105%")],
                &["BAT0/status"],
                (false, 40, "Discharging"),
            ),
            (
                "only a gamepad's battery, which is not the machine's",
                &[("BAT0/scope", "Device")],
                &["BAT1", "ACAD"],
                (true, 100, "Full"),
            ),
        ] {
            put(&supply, files);
            for path in gone.iter().map(|name| supply.join(name)) {
                fs::remove_file(&path)
                    .or_else(|_| fs::remove_dir_all(&path))
                    .unwrap();
            }
            let (online, charge, status) = daemon(root).telemetry();
            assert_eq!((online, charge, status.as_str()), want, "{case}");
        }

        // A hundred quick changes each apply in full; with no CPU files, mains means the defaults.
        let empty = root.join("empty");
        let mut mock = daemon(&empty);
        mock.mock = true;
        let start = Instant::now();
        let battery = ["BATTERY", "power", "light_3b", "powersave", "low"];
        let mains = ["AC", "balance_performance", "heavy", "performance", "high"];
        for want in [battery, mains].repeat(50) {
            mock.apply(want[0]);
            let state = daemon(&empty).state;
            assert_eq!(state.ac_online, want == mains);
            let seen = [
                &state.power_source,
                &state.cpu_epp,
                &state.active_model_tier,
                &state.governor,
                &state.gpu_power_state,
            ];
            assert_eq!(seen, want);
        }
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn damaged_files_and_other_programs_leave_a_usable_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // The numbers of the Python, but for the last: a charge beyond 32 bits is ignored here.
        put(root, &LAPTOP);
        put(root, &[(ONLINE, "0"), (STATUS, "Discharging")]);
        for (charge, want) in [
            ("invalid_string", 100),
            ("", 100),
            ("105%", 100),
            ("-20", -20),
            ("99.999", 100),
            ("N/A", 100),
            ("\0\u{1}\u{2}\u{ff}", 100),
            ("   \n\t  ", 100),
            ("1000000000000000000000", 100),
        ] {
            put(root, &[(CHARGE, charge)]);
            let wanted = (false, want, "Discharging".into());
            assert_eq!(daemon(root).telemetry(), wanted, "charge {charge:?}");
        }
        fs::write(root.join(CHARGE), b"\0\x01\x02\xff").unwrap();
        let wanted = (false, 100, "Discharging".into());
        assert_eq!(daemon(root).telemetry(), wanted, "a charge not in UTF-8");

        for (saved, want) in [
            ("", ["AC", "balance_performance"]),
            ("{\"power_source\":", ["AC", "balance_performance"]),
            ("{broken json}", ["AC", "balance_performance"]),
            (
                "{\"power_source\": \"BATTERY\", \"cpu_epp\": \"power\"}",
                ["BATTERY", "power"],
            ),
        ] {
            put(root, &[("run/state.json", saved)]);
            let state = daemon(root).state;
            assert_eq!([&*state.power_source, &*state.cpu_epp], want, "{saved:?}");
            let rest = (
                &*state.active_model_tier,
                state.battery_pct,
                state.ac_online,
            );
            assert_eq!(rest, ("heavy", 100, true), "{saved:?}");
        }
    }

    #[test]
    fn programs_that_poll_together_keep_the_state_file_whole() {
        // Every program is this test, started again.
        if let Ok(root) = std::env::var("MIOS_TEST_POWER_ROOT") {
            let state = format!("{root}/run/state.json");
            let args = ["--sysfs-root", &root, "--state-file", &state, "--json"];
            let args = args.map(str::to_owned);
            std::process::exit((0..20).map(|_| main(&args)).max().unwrap());
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        put(root, &LAPTOP);
        let mut shared = daemon(root);
        shared.poll();
        let programs: Vec<_> = (0..5)
            .map(|_| {
                let test =
                    "port::powerd::tests::programs_that_poll_together_keep_the_state_file_whole";
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "--nocapture", test])
                    .env("MIOS_TEST_POWER_ROOT", root)
                    // No real podman.
                    .env("PATH", "/nonexistent")
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let saved = || {
            let text = fs::read(root.join("run/state.json")).unwrap();
            serde_json::from_slice::<State>(&text).unwrap()
        };
        for source in ["BATTERY", "AC"].repeat(10) {
            put(root, &[(ONLINE, if source == "AC" { "1" } else { "0" })]);
            shared.apply(source);
            assert!(["AC", "BATTERY"].contains(&&*saved().power_source));
            std::thread::sleep(Duration::from_millis(5));
        }
        for program in programs {
            let done = program.wait_with_output().unwrap();
            let said = String::from_utf8_lossy(&done.stderr);
            assert!(done.status.success() && !said.contains("Failed"), "{said}");
            assert!(String::from_utf8_lossy(&done.stdout).contains("\"power_source\""));
        }
        daemon(root).poll();
        assert_eq!(saved().power_source, "AC");
    }

    #[test]
    fn checks_arguments_and_limits_commands() {
        for (args, want) in [
            (
                &["--set-state", "--json"][..],
                Some("argument --set-state: expected one argument"),
            ),
            (
                &["--poll-interval=x"],
                Some("argument --poll-interval: invalid float value: 'x'"),
            ),
            (&["--bogus"], Some("unrecognized arguments: --bogus")),
            (
                &["--mock=1"],
                Some("argument --mock: ignored explicit argument '1'"),
            ),
            (&["--poll-interval", "-5", "--set-state=dc"], None),
        ] {
            let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(parse(&args).err().as_deref(), want, "{args:?}");
        }

        // A podman that hangs or leaves a helper behind does not hold the daemon.
        let start = Instant::now();
        let helper = ["sh", "-c", "sleep 4 & echo running"];
        for (argv, limit, want) in [
            (&helper[..], 3000, Some((true, b"running\n".to_vec()))),
            (&["sleep", "4"], 100, None),
            (&["false"], 5000, Some((false, Vec::new()))),
            (&["/no/such/podman"], 5000, None),
        ] {
            let done = finish(argv, Duration::from_millis(limit));
            assert_eq!(done, want, "{argv:?}");
        }
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
