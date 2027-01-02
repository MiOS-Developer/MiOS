// AI-hint: Thermal governor daemon: lowers the CPU energy preference and the GPU power limit before silicon throttles, then gives the power profile its own values back.
// AI-related: usr/libexec/mios/mios-thermald, usr/lib/systemd/system/mios-thermald.service, usr/share/doc/mios/manual/ch88-proactive-thermal-governor.md
use crate::support::{float_repr, quiet_pipe, run, Finished, Json};
use std::{
    fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-thermald", main)];

const TARGET_TEMP: f64 = 75.0;
const PROACTIVE_TEMP: f64 = 78.0;
const CRITICAL_TEMP: f64 = 85.0;
const RECOVERY_TEMP: f64 = 70.0;
const RECOVERY_HOLD_SECONDS: f64 = 10.0;
const DEFAULT_GPU_WATTS: f64 = 250.0;
/// nvidia-smi is a process; the sysfs sensors are read on every tick.
const NVIDIA_POLL: Duration = Duration::from_secs(5);
/// Fastest first.
const EPP: [&str; 4] = [
    "performance",
    "balance_performance",
    "balance_power",
    "power",
];
const NORMAL: &str = "NORMAL";
const PROACTIVE: &str = "PROACTIVE_THROTTLE";
const EMERGENCY: &str = "EMERGENCY_THROTTLE";
const RECOVERING: &str = "RECOVERING";
const MANUAL: &str = "MANUAL";

const USAGE: &str = "usage: mios-thermald [-h] {daemon,status,set-policy} [options]";
const HELP: &str = "
Lowers CPU and GPU power before the hardware throttles, and restores the power profile after cooldown.

commands:
  daemon       run the regulation loop
    --interval SECONDS   time between ticks (default: 1.0)
    --once               run one tick and exit
    --ticks N            run N ticks and exit
    --dt SECONDS         simulated time per tick, without waiting
  status       show temperatures, power limits and governor state
    --json               print JSON
  set-policy   set the CPU preference or the GPU limit by hand
    --epp {performance,balance_performance,balance_power,power}
    --gpu-cap WATTS      50 to 600

options for every command:
  -h, --help             show this help
  -v, --verbose          log debug messages
  --dry-run              change no hardware setting
  --mock                 never call nvidia-smi
  --sysfs-root PATH      where sys/ is found (default: $MIOS_SYSFS_ROOT or /)";

static VERBOSE: AtomicBool = AtomicBool::new(false);

/// A closed stderr must not stop the daemon, so a failed write is ignored.
fn log(level: &str, message: &str) {
    if level != "DEBUG" || VERBOSE.load(Ordering::Relaxed) {
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
        let _ = writeln!(io::stderr(), "{now} [{level}] mios-thermald: {message}");
    }
}

fn round(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().unwrap_or(value)
}

fn rounded(value: f64, places: usize) -> Json {
    Json::Float(round(value, places))
}

fn unix_time() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64())
}

fn read(path: PathBuf) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_owned())
}

fn number(path: PathBuf) -> Option<f64> {
    read(path)?.parse().ok()
}

fn names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

/// GPU temperature (°C), power draw (W) and power limit (W) of the first line nvidia-smi printed.
fn nvidia_reading(stdout: &[u8]) -> Option<[f64; 3]> {
    let line = std::str::from_utf8(stdout).ok()?.trim().lines().next()?;
    let values: Result<Vec<f64>, _> = line.split(',').map(|v| v.trim().parse()).collect();
    values.ok()?.try_into().ok()
}

/// The NVIDIA GPU of the live machine; the tests put their own in its place.
trait Nvidia {
    fn present(&self) -> bool;
    fn installed(&self) -> bool;
    fn smi(&self, args: &[&str], limit: Duration) -> io::Result<Finished>;
    fn now(&self) -> Instant;
}

struct Driver;

impl Nvidia for Driver {
    fn present(&self) -> bool {
        Path::new("/proc/driver/nvidia/gpus").is_dir()
    }

    fn installed(&self) -> bool {
        let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
        std::env::split_paths(&path).any(|dir| {
            fs::metadata(dir.join("nvidia-smi"))
                .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
        })
    }

    fn smi(&self, args: &[&str], limit: Duration) -> io::Result<Finished> {
        run(&[&["nvidia-smi"], args].concat(), None, Some(limit))
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

fn query_nvidia(nvidia: &dyn Nvidia) -> Option<[f64; 3]> {
    let args = [
        "--query-gpu=temperature.gpu,power.draw,power.limit",
        "--format=csv,noheader,nounits",
    ];
    let reading = nvidia
        .smi(&args, Duration::from_secs(2))
        .ok()
        .filter(|done| !done.timed_out)
        .and_then(|done| nvidia_reading(&done.stdout));
    if reading.is_none() {
        log("DEBUG", "nvidia-smi query failed");
    }
    reading
}

struct Gpu {
    temp: f64,
    draw: f64,
    /// None when the limit was not read on this call.
    cap: Option<f64>,
    source: String,
}

struct Machine<'a> {
    options: &'a Options,
    /// None on a mock machine or another root.
    nvidia: Option<&'a dyn Nvidia>,
    reading: Option<[f64; 3]>,
    reading_due: Option<Instant>,
}

impl<'a> Machine<'a> {
    fn new(options: &'a Options) -> Self {
        let live = !options.mock && options.root == Path::new("/");
        Machine {
            options,
            nvidia: live.then_some(&Driver),
            reading: None,
            reading_due: None,
        }
    }

    /// The package sensor, or else the hottest one, and its path.
    fn cpu_temp(&self) -> (f64, String) {
        let base = self.options.root.join("sys/class/hwmon");
        if !base.is_dir() {
            return (45.0, "fallback:no_hwmon_dir".into());
        }
        let entries = match names(&base) {
            Ok(entries) => entries,
            Err(error) => {
                log(
                    "WARNING",
                    &format!("Failed to list hwmon directory: {error}"),
                );
                return (45.0, "error:hwmon_unreadable".into());
            }
        };
        let mut package = None;
        let mut hottest: Option<(f64, String)> = None;
        for dir in entries.iter().map(|entry| base.join(entry)) {
            for name in names(&dir).unwrap_or_default() {
                if !(name.starts_with("temp") && name.ends_with("_input")) {
                    continue;
                }
                let path = dir.join(&name);
                let Some(temp) = number(path.clone()).map(|milli| milli / 1000.0) else {
                    continue;
                };
                let found = (temp, path.display().to_string());
                let prefix = name.split('_').next().unwrap_or_default();
                let label = read(dir.join(format!("{prefix}_label"))).unwrap_or_default();
                let label = label.to_lowercase();
                if ["package id 0", "tctl", "tdie", "cpu", "soc"]
                    .iter()
                    .any(|word| label.contains(word))
                {
                    package = Some(found.clone());
                }
                if hottest.as_ref().is_none_or(|best| temp > best.0) {
                    hottest = Some(found);
                }
            }
        }
        package
            .or(hottest)
            .unwrap_or((45.0, "fallback:no_temp_nodes".into()))
    }

    fn gpu_hwmons(&self) -> Vec<PathBuf> {
        let drm = self.options.root.join("sys/class/drm");
        let mut found = Vec::new();
        for card in names(&drm).unwrap_or_default() {
            if card.starts_with("card") {
                let dir = drm.join(card).join("device/hwmon");
                let hwmons = names(&dir).unwrap_or_default();
                found.extend(hwmons.into_iter().map(|name| dir.join(name)));
            }
        }
        found
    }

    /// The hottest GPU, with the draw and limit of the one whose limit can be set.
    fn gpu(&mut self) -> Gpu {
        let (mut hottest, mut draw, mut cap) = (None, 40.0, None);
        for dir in self.gpu_hwmons() {
            let Some(temp) = number(dir.join("temp1_input")).map(|milli| milli / 1000.0) else {
                continue;
            };
            if hottest.as_ref().is_none_or(|(best, _)| temp > *best) {
                hottest = Some((temp, format!("drm:{}/temp1_input", dir.display())));
            }
            if cap.is_none() {
                cap = number(dir.join("power1_cap")).map(|micro| micro / 1e6);
                if let Some(micro) = cap.and_then(|_| number(dir.join("power1_average"))) {
                    draw = micro / 1e6;
                }
            }
        }
        let nvidia = self.nvidia.filter(|gpu| cap.is_none() && gpu.present());
        if let Some(nvidia) = nvidia {
            if self.reading_due.is_none_or(|due| nvidia.now() >= due) {
                self.reading = query_nvidia(nvidia);
                self.reading_due = Some(nvidia.now() + NVIDIA_POLL);
                cap = self.reading.map(|reading| reading[2]);
            }
            if let Some([temp, watts, _]) = self.reading {
                draw = watts;
                if hottest.as_ref().is_none_or(|(best, _)| temp > *best) {
                    hottest = Some((temp, "nvidia-smi".into()));
                }
            }
        }
        let (temp, source) = hottest.unwrap_or((42.0, "fallback:default".into()));
        Gpu {
            temp,
            draw,
            cap,
            source,
        }
    }

    fn cpufreq_dirs(&self) -> Vec<PathBuf> {
        let base = self.options.root.join("sys/devices/system/cpu");
        let mut cpus = names(&base).unwrap_or_default();
        cpus.retain(|name| {
            name.strip_prefix("cpu")
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        });
        cpus.iter()
            .map(|cpu| base.join(cpu).join("cpufreq"))
            .collect()
    }

    /// Energy preference, average MHz, and the number of cores that report a frequency.
    fn cpufreq(&self) -> (String, f64, i64) {
        let (mut epp, mut total, mut cores) = (EPP[0].to_owned(), 0.0, 0);
        for dir in self.cpufreq_dirs() {
            if let Some(value) = read(dir.join("energy_performance_preference")) {
                if !value.is_empty() {
                    epp = value;
                }
            }
            if let Some(khz) = number(dir.join("scaling_cur_freq")) {
                total += khz;
                cores += 1;
            }
        }
        if cores == 0 {
            return (epp, 3200.0, 1);
        }
        (epp, total / 1000.0 / cores as f64, cores)
    }

    fn set_cpu_epp(&self, epp: &str) -> bool {
        if !self.options.root.join("sys/devices/system/cpu").is_dir() {
            log("DEBUG", "CPU sysfs directory not found; EPP left alone");
            return true;
        }
        let (mut success, mut modified) = (true, 0);
        for dir in self.cpufreq_dirs() {
            let path = dir.join("energy_performance_preference");
            if !path.is_file() {
                continue;
            }
            if self.options.dry_run {
                modified += 1;
                continue;
            }
            match fs::write(&path, format!("{epp}\n")) {
                Ok(()) => modified += 1,
                Err(error) if error.raw_os_error() == Some(libc::EBUSY) => {
                    log("INFO", "CPU EPP is fixed by the performance governor");
                    return false;
                }
                Err(error) => {
                    let path = path.display();
                    log(
                        "WARNING",
                        &format!("Failed to write EPP to {path}: {error}"),
                    );
                    success = false;
                }
            }
        }
        let dry_run = self.options.dry_run;
        log(
            "INFO",
            &format!("EPP applied '{epp}' across {modified} core(s) (dry_run={dry_run})"),
        );
        success
    }

    fn set_gpu_cap(&self, watts: f64) -> bool {
        let shown = float_repr(watts);
        let cap_file = self
            .gpu_hwmons()
            .into_iter()
            .map(|dir| dir.join("power1_cap"))
            .find(|path| path.is_file());
        if let Some(path) = cap_file {
            let file = path.display();
            if self.options.dry_run {
                log(
                    "INFO",
                    &format!("DRM GPU cap simulation: {shown}W -> {file}"),
                );
                return true;
            }
            return match fs::write(&path, format!("{}\n", (watts * 1e6) as i64)) {
                Ok(()) => {
                    log("INFO", &format!("DRM GPU cap written: {shown}W to {file}"));
                    true
                }
                Err(error) => {
                    log(
                        "WARNING",
                        &format!("Failed to write GPU cap to {file}: {error}"),
                    );
                    false
                }
            };
        }
        let Some(nvidia) = self.nvidia.filter(|gpu| gpu.installed()) else {
            log("DEBUG", &format!("No GPU limit to set to {shown}W"));
            return true;
        };
        let whole = (watts as i64).to_string();
        if self.options.dry_run {
            log("INFO", &format!("nvidia-smi simulation: -pl {whole}"));
            return true;
        }
        let problem = match nvidia.smi(&["-pl", &whole], Duration::from_secs(3)) {
            Ok(done) if done.timed_out => "timed out after 3 seconds".into(),
            Ok(done) if done.code == 0 => {
                log("INFO", &format!("nvidia-smi GPU cap applied: {shown}W"));
                return true;
            }
            Ok(done) => {
                let stderr = String::from_utf8_lossy(&done.stderr);
                format!("failed (exit {}): {}", done.code, stderr.trim())
            }
            Err(error) => format!("execution error: {error}"),
        };
        log("WARNING", &format!("nvidia-smi {problem}"));
        false
    }

    fn state_file(&self) -> PathBuf {
        if self.options.root != Path::new("/") {
            return self.options.root.join("run/mios/thermald_state.json");
        }
        // SAFETY: the path is a NUL-terminated literal.
        if unsafe { libc::access(c"/run/mios".as_ptr(), libc::W_OK) } == 0 {
            return "/run/mios/thermald_state.json".into();
        }
        "/tmp/mios_thermald_state.json".into()
    }

    fn load_state(&self) -> Option<Json> {
        // A FIFO planted in /tmp must not hold up the daemon.
        let file = Some(self.state_file()).filter(|path| path.is_file())?;
        let text = fs::read_to_string(file).ok()?;
        Json::parse(&text)
            .ok()
            .filter(|state| matches!(state, Json::Dict(_)))
    }

    fn save_state(&self, state: &Json) {
        let path = self.state_file();
        let saved = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&path, state.pretty(2, false, true)));
        if let Err(error) = saved {
            let path = path.display();
            log("DEBUG", &format!("Unable to save state to {path}: {error}"));
        }
    }
}

fn number_at(state: Option<&Json>, key: &str) -> Option<f64> {
    match state?.get(key)? {
        Json::Int(value) => Some(*value as f64),
        Json::Float(value) => Some(*value),
        _ => None,
    }
}

fn text_at(state: Option<&Json>, key: &str) -> Option<String> {
    Some(state?.get(key)?.as_str()?.to_owned())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

/// PID control with rate-of-rise anticipation; a throttle holds until the machine stays cool.
#[derive(Default)]
struct Governor {
    state: String,
    recovery_seconds: f64,
    integral: f64,
    last_temp: Option<f64>,
    rate_of_rise: f64,
    pid_output: f64,
    epp: String,
    gpu_cap: f64,
    default_epp: String,
    default_gpu_cap: f64,
}

impl Governor {
    /// Decide `epp` and `gpu_cap` for `temp` after `dt` seconds; true when either changed.
    fn update(&mut self, temp: f64, dt: f64) -> bool {
        self.rate_of_rise = self.last_temp.map_or(0.0, |last| (temp - last) / dt);
        self.last_temp = Some(temp);
        let error = temp - TARGET_TEMP;
        self.integral = (self.integral + error * dt).clamp(-25.0, 25.0);
        self.pid_output = 1.5 * error + 0.05 * self.integral + 2.0 * self.rate_of_rise;

        let throttled = [PROACTIVE, EMERGENCY].contains(&self.state.as_str());
        let mut recovery_seconds = 0.0;
        // The state, the preference and the share of the GPU limit; None keeps all three.
        let choice = if temp >= CRITICAL_TEMP {
            Some((EMERGENCY, EPP[2], 0.75))
        } else if temp >= PROACTIVE_TEMP
            || (temp >= TARGET_TEMP && self.rate_of_rise >= 1.2)
            || self.pid_output >= 12.0
        {
            if temp >= 80.0 || self.rate_of_rise >= 2.0 {
                Some((PROACTIVE, EPP[2], 0.80))
            } else {
                Some((PROACTIVE, EPP[1], 0.85))
            }
        } else if temp < RECOVERY_TEMP {
            let cooling = throttled || self.state == RECOVERING;
            if cooling {
                recovery_seconds = self.recovery_seconds + dt;
            }
            if cooling && recovery_seconds < RECOVERY_HOLD_SECONDS {
                Some((RECOVERING, EPP[1], 0.90))
            } else {
                self.integral = 0.0;
                Some((NORMAL, self.default_epp.as_str(), 1.0))
            }
        } else if throttled {
            None
        } else {
            Some((NORMAL, self.default_epp.as_str(), 1.0))
        };
        self.recovery_seconds = recovery_seconds;

        let (mut epp, mut gpu_cap) = (self.epp.clone(), self.gpu_cap);
        if let Some((state, preference, share)) = choice {
            self.state = state.into();
            epp = preference.into();
            gpu_cap = self.default_gpu_cap * share;
        }
        // Never above the power profile's own setting; whole watts, as the drivers store them.
        let rank = |name: &str| EPP.iter().position(|known| *known == name);
        if rank(&epp)
            .zip(rank(&self.default_epp))
            .is_some_and(|(a, b)| b > a)
        {
            epp.clone_from(&self.default_epp);
        }
        gpu_cap = gpu_cap.trunc();
        let changed = epp != self.epp || (gpu_cap - self.gpu_cap).abs() > 0.5;
        self.epp = epp;
        self.gpu_cap = gpu_cap;
        changed
    }
}

fn daemon(mut machine: Machine) -> i32 {
    let options = machine.options;
    let cached = machine.load_state();
    let cached = cached.as_ref();
    let mut governor = Governor {
        state: text_at(cached, "governor_state").unwrap_or_else(|| NORMAL.into()),
        recovery_seconds: number_at(cached, "recovery_seconds").unwrap_or(0.0),
        ..Governor::default()
    };
    // The power profile owns the CPU EPP and the GPU limit; this daemon lowers each of them and gives it back.
    // found: both as this daemon left them. A value that differs was set by a profile since.
    let section = |name| cached.and_then(|state| state.get(name));
    let mut found_epp = text_at(section("found"), "epp");
    let mut found_cap = number_at(section("found"), "gpu_cap");
    let mut profile_epp = text_at(section("profile"), "epp");
    let mut profile_cap = number_at(section("profile"), "gpu_cap");
    let mut gpu_due = false;
    let mut last_time = None;
    log(
        "INFO",
        &format!(
            "Starting mios-thermald daemon (interval={}s, sysfs_root={}, dry_run={}, mock={}, once={}, dt_step={})",
            float_repr(options.interval),
            options.root.display(),
            options.dry_run,
            options.mock,
            options.once,
            options.dt.map_or("None".into(), float_repr),
        ),
    );

    let mut tick = 0;
    loop {
        tick += 1;
        let now = unix_time();
        let dt = match (options.dt, last_time) {
            (Some(step), None) => step,
            (step, last) => step
                .or(last.map(|last| now - last))
                .filter(|dt| *dt > 0.0)
                .unwrap_or(1.0),
        };
        last_time = Some(now);

        let (cpu_temp, cpu_sensor) = machine.cpu_temp();
        let gpu = machine.gpu();
        let (mut seen_epp, freq, cores) = machine.cpufreq();
        let mut seen_cap = gpu.cap.or(found_cap).unwrap_or(DEFAULT_GPU_WATTS);

        let changed = found_epp.as_ref() != Some(&seen_epp);
        if changed || profile_epp.is_none() {
            profile_epp = Some(seen_epp.clone());
        }
        if changed || tick == 1 {
            governor.epp.clone_from(&seen_epp);
        }
        let changed = found_cap != Some(seen_cap);
        if changed || profile_cap.is_none() {
            profile_cap = Some(seen_cap);
        }
        if changed || tick == 1 {
            governor.gpu_cap = seen_cap;
        }
        governor.default_epp = profile_epp.clone().unwrap_or_default();
        governor.default_gpu_cap = profile_cap.unwrap_or(seen_cap);

        let previous = governor.state.clone();
        let temp = cpu_temp.max(gpu.temp);
        if governor.update(temp, dt) {
            log(
                "INFO",
                &format!(
                    "[Thermal Governor Transition] {previous} -> {} | Effective: {}°C (dT/dt: {:+.2}°C/s) -> EPP: {}, GPU Cap: {}W",
                    governor.state,
                    float_repr(round(temp, 2)),
                    round(governor.rate_of_rise, 3),
                    governor.epp,
                    float_repr(governor.gpu_cap),
                ),
            );
            machine.set_cpu_epp(&governor.epp);
            seen_epp = machine.cpufreq().0;
            gpu_due = true;
        }
        if gpu_due && gpu.cap.is_some() {
            gpu_due = false;
            if machine.set_gpu_cap(governor.gpu_cap) && !options.dry_run {
                seen_cap = governor.gpu_cap;
            }
        }

        let knobs = |epp: &String, cap| {
            dict([
                ("epp", Json::Str(epp.clone())),
                ("gpu_cap", Json::Float(cap)),
            ])
        };
        let profile = knobs(&governor.default_epp, governor.default_gpu_cap);
        let recovery = rounded(governor.recovery_seconds, 1);
        let headroom = rounded((95.0 - temp).max(0.0), 1);
        machine.save_state(&dict([
            ("timestamp", Json::Float(unix_time())),
            ("cpu_temp", Json::Float(cpu_temp)),
            ("cpu_sensor", Json::Str(cpu_sensor)),
            ("gpu_temp", Json::Float(gpu.temp)),
            ("gpu_draw_watts", Json::Float(gpu.draw)),
            ("gpu_cap_watts", Json::Float(governor.gpu_cap)),
            ("gpu_source", Json::Str(gpu.source)),
            ("cpu_freq_mhz", Json::Float(freq)),
            ("cpu_cores", Json::Int(cores)),
            ("active_epp", Json::Str(governor.epp.clone())),
            ("governor_state", Json::Str(governor.state.clone())),
            ("found", knobs(&seen_epp, seen_cap)),
            ("profile", profile),
            ("rate_of_rise", rounded(governor.rate_of_rise, 3)),
            ("pid_output", rounded(governor.pid_output, 2)),
            ("recovery_seconds", recovery),
            ("headroom_to_95c", headroom),
        ]));
        found_epp = Some(seen_epp);
        found_cap = Some(seen_cap);

        if options.once || options.ticks.is_some_and(|limit| tick >= limit) {
            return 0;
        }
        if options.dt.is_none() {
            match Duration::try_from_secs_f64(options.interval) {
                Ok(pause) => std::thread::sleep(pause),
                Err(error) => {
                    log("ERROR", &format!("--interval: {error}"));
                    return 1;
                }
            }
        }
    }
}

fn status(options: &Options) -> i32 {
    let mut machine = Machine::new(options);
    let cached = machine.load_state();
    // A state this old says nothing about what the governor does now.
    let fresh = cached
        .as_ref()
        .filter(|state| unix_time() - number_at(Some(state), "timestamp").unwrap_or(0.0) < 60.0);
    let (cpu_temp, sensor) = machine.cpu_temp();
    let gpu = machine.gpu();
    let (epp, freq, cores) = machine.cpufreq();
    let rate = number_at(fresh, "rate_of_rise").unwrap_or(0.0);
    let recovery = number_at(fresh, "recovery_seconds").unwrap_or(0.0);
    let cap = number_at(fresh, "gpu_cap_watts")
        .or(gpu.cap)
        .unwrap_or(DEFAULT_GPU_WATTS);
    let temp = cpu_temp.max(gpu.temp);
    let state = if temp >= CRITICAL_TEMP {
        EMERGENCY.into()
    } else if temp >= PROACTIVE_TEMP {
        PROACTIVE.into()
    } else {
        text_at(fresh, "governor_state").unwrap_or_else(|| NORMAL.into())
    };
    let headroom = (95.0 - temp).max(0.0);

    if options.json {
        let cpu = dict([
            ("temperature_c", rounded(cpu_temp, 2)),
            ("sensor", Json::Str(sensor)),
            ("frequency_mhz", rounded(freq, 1)),
            ("cores", Json::Int(cores)),
            ("epp", Json::Str(epp)),
        ]);
        let gpu = dict([
            ("temperature_c", rounded(gpu.temp, 2)),
            ("power_draw_w", rounded(gpu.draw, 1)),
            ("power_cap_w", rounded(cap, 1)),
            ("source", Json::Str(gpu.source)),
        ]);
        let hold = Json::Float(RECOVERY_HOLD_SECONDS);
        let governor = dict([
            ("state", Json::Str(state)),
            ("rate_of_rise_c_per_sec", rounded(rate, 3)),
            ("recovery_hold_seconds", rounded(recovery, 1)),
            ("recovery_required_seconds", hold),
            ("headroom_to_silicon_throttle_c", rounded(headroom, 1)),
        ]);
        let all = dict([("cpu", cpu), ("gpu", gpu), ("governor", governor)]);
        println!("{}", all.pretty(2, false, true));
        return 0;
    }
    println!("=== MiOS Proactive Thermal Governor Status ===");
    println!("  Governor State      : {state}");
    println!("  CPU Temperature     : {cpu_temp:.1}°C (Sensor: {sensor})");
    println!("  CPU Frequency / EPP : {freq:.1} MHz across {cores} core(s) | EPP: {epp}");
    println!(
        "  GPU Temperature     : {:.1}°C (Source: {})",
        gpu.temp, gpu.source
    );
    println!("  GPU Power Draw/Cap  : {:.1} W / {cap:.1} W", gpu.draw);
    println!("  Rate of Rise (dT/dt): {rate:+.2}°C/s");
    if recovery > 0.0 {
        println!("  Cooldown Progress   : {recovery:.1}s / {RECOVERY_HOLD_SECONDS:.1}s");
    }
    println!("  Headroom to 95°C    : {headroom:.1}°C");
    0
}

fn set_policy(options: &Options) -> i32 {
    let machine = Machine::new(options);
    let mut success = true;
    let mut changes = vec![("governor_state", Json::Str(MANUAL.into()))];
    if let Some(epp) = &options.epp {
        success &= machine.set_cpu_epp(epp);
        changes.push(("active_epp", Json::Str(epp.clone())));
    }
    if let Some(watts) = options.gpu_cap {
        if !(50.0..=600.0).contains(&watts) {
            eprintln!(
                "Error: GPU power cap {}W is out of plausible safety range (50W - 600W).",
                float_repr(watts)
            );
            return 1;
        }
        success &= machine.set_gpu_cap(watts);
        changes.push(("gpu_cap_watts", Json::Float(watts)));
    }
    changes.push(("timestamp", Json::Float(unix_time())));

    let mut rows = match machine.load_state() {
        Some(Json::Dict(rows)) => rows,
        _ => Vec::new(),
    };
    for (key, value) in changes {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.into(), value)),
        }
    }
    machine.save_state(&Json::Dict(rows));
    println!(
        "Policy override applied: EPP={}, GPU Cap={}W (state: {MANUAL})",
        options.epp.as_deref().unwrap_or("unchanged"),
        options.gpu_cap.map_or("unchanged".into(), float_repr),
    );
    i32::from(!success)
}

#[derive(Default)]
struct Options {
    command: String,
    verbose: bool,
    dry_run: bool,
    mock: bool,
    root: PathBuf,
    interval: f64,
    once: bool,
    ticks: Option<i64>,
    dt: Option<f64>,
    json: bool,
    epp: Option<String>,
    gpu_cap: Option<f64>,
}

/// `os.path.abspath`: the root decides whether this is the live machine, so `/x/..` must read as `/`.
fn absolute(path: &str) -> io::Result<PathBuf> {
    let mut clean = PathBuf::from("/");
    for part in std::path::absolute(path)?.components() {
        match part {
            Component::ParentDir => {
                clean.pop();
            }
            Component::Normal(name) => clean.push(name),
            _ => {}
        }
    }
    Ok(clean)
}

/// None when help was asked for.
fn parse(args: &[String]) -> Result<Option<Options>, String> {
    let mut root = std::env::var("MIOS_SYSFS_ROOT").unwrap_or_default();
    let mut options = Options {
        interval: 1.0,
        ..Options::default()
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let command = options.command.as_str();
        if command.is_empty() && ["daemon", "status", "set-policy"].contains(&arg.as_str()) {
            options.command.clone_from(arg);
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg.as_str(), None),
        };
        let switch = match (flag, command) {
            ("-h" | "--help", _) => return Ok(None),
            ("-v" | "--verbose", _) => &mut options.verbose,
            ("--dry-run", _) => &mut options.dry_run,
            ("--mock", _) => &mut options.mock,
            ("--once", "daemon") => &mut options.once,
            ("--json", "status") => &mut options.json,
            ("--sysfs-root", _)
            | ("--interval" | "--ticks" | "--dt", "daemon")
            | ("--epp" | "--gpu-cap", "set-policy") => {
                let value = inline
                    .or_else(|| {
                        let next = args.next()?.as_str();
                        (!next.starts_with('-') || next.parse::<f64>().is_ok()).then_some(next)
                    })
                    .ok_or_else(|| format!("argument {flag}: expected one argument"))?;
                let bad = || format!("argument {flag}: invalid value: '{value}'");
                let float = || value.trim().parse::<f64>().map_err(|_| bad());
                match flag {
                    "--sysfs-root" => root = value.into(),
                    "--interval" => options.interval = float()?,
                    "--dt" => options.dt = Some(float()?),
                    "--gpu-cap" => options.gpu_cap = Some(float()?),
                    "--ticks" => options.ticks = Some(value.trim().parse().map_err(|_| bad())?),
                    _ if EPP.contains(&value) => options.epp = Some(value.into()),
                    _ => return Err(format!("{} (choose from {})", bad(), EPP.join(", "))),
                }
                continue;
            }
            _ => return Err(format!("unrecognized argument: {arg}")),
        };
        if inline.is_some() {
            return Err(format!("argument {flag}: takes no value"));
        }
        *switch = true;
    }
    if options.command.is_empty() {
        return Err("a command is required: daemon, status or set-policy".into());
    }
    if options.command == "set-policy" && options.epp.is_none() && options.gpu_cap.is_none() {
        return Err("At least one of --epp or --gpu-cap must be specified.".into());
    }
    options.root = absolute(if root.is_empty() { "/" } else { &root })
        .map_err(|error| format!("argument --sysfs-root: {error}"))?;
    Ok(Some(options))
}

fn main(args: &[String]) -> i32 {
    let options = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            quiet_pipe();
            println!("{USAGE}\n{HELP}");
            return 0;
        }
        Err(message) => {
            eprintln!("{USAGE}\nmios-thermald: error: {message}");
            return 2;
        }
    };
    VERBOSE.store(options.verbose, Ordering::Relaxed);
    if options.command == "daemon" {
        return daemon(Machine::new(&options));
    }
    quiet_pipe();
    if options.command == "status" {
        status(&options)
    } else {
        set_policy(&options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const EPP_FILE: &str = "sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference";
    const CPU: &str = "sys/class/hwmon/hwmon0/temp1_input";
    const CAP: &str = "sys/class/drm/card1/device/hwmon/hwmon2/power1_cap";

    fn write(root: &Path, file: &str, value: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{value}\n")).unwrap();
    }

    /// Make `root` a machine with a CPU, an iGPU without a limit, and a GPU with one, and no saved state.
    fn host(root: &Path) {
        fs::remove_dir_all(root).unwrap();
        for (file, value) in [
            ("sys/class/hwmon/hwmon0/temp1_label", "Tctl"),
            (
                "sys/class/drm/card0/device/hwmon/hwmon1/temp1_input",
                "45000",
            ),
            (
                "sys/class/drm/card1/device/hwmon/hwmon2/temp1_input",
                "45000",
            ),
            (EPP_FILE, "performance"),
            (CAP, "450000000"),
        ] {
            write(root, file, value);
        }
    }

    /// A GPU without a limit in sysfs; the clock moves one second with each tick, and the CPU cools at 20.
    struct FakeGpu {
        cpu: PathBuf,
        started: Instant,
        ticks: Cell<u32>,
        queries: Cell<u32>,
        limit: Cell<f64>,
        limit_when_hot: Cell<f64>,
    }

    impl Nvidia for FakeGpu {
        fn present(&self) -> bool {
            self.ticks.set(self.ticks.get() + 1);
            if self.ticks.get() == 20 {
                self.limit_when_hot.set(self.limit.get());
                fs::write(&self.cpu, "60000").unwrap();
            }
            true
        }

        fn installed(&self) -> bool {
            true
        }

        fn smi(&self, args: &[&str], _: Duration) -> io::Result<Finished> {
            let mut stdout = String::new();
            if let ["-pl", watts] = args {
                self.limit.set(watts.parse().unwrap());
            } else {
                self.queries.set(self.queries.get() + 1);
                stdout = format!("45, 50.00, {}\n", self.limit.get());
            }
            Ok(Finished {
                code: 0,
                stdout: stdout.into(),
                stderr: Vec::new(),
                timed_out: false,
            })
        }

        fn now(&self) -> Instant {
            self.started + Duration::from_secs(self.ticks.get().into())
        }
    }

    #[test]
    fn commands_regulate_a_scratch_machine() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let tool = |line: &str| {
            let mut args: Vec<String> = line.split(' ').map(Into::into).collect();
            args.push(format!("--sysfs-root={}", root.display()));
            main(&args)
        };
        let state = || {
            let text = fs::read_to_string(root.join("run/mios/thermald_state.json")).unwrap();
            Json::parse(&text).unwrap()
        };
        let file = |name: &str| read(root.join(name)).unwrap();

        // Unreadable sensors and an unreadable state fall back.
        write(root, CPU, "CORRUPT");
        write(root, "run/mios/thermald_state.json", "[1");
        assert_eq!(tool("daemon --once --mock"), 0);
        let saved = state();
        assert_eq!(
            text_at(Some(&saved), "cpu_sensor").unwrap(),
            "fallback:no_temp_nodes"
        );
        assert_eq!(number_at(Some(&saved), "gpu_temp"), Some(42.0));

        host(root);
        for (line, code) in [
            ("set-policy --gpu-cap 601 --mock", 1),
            ("set-policy --gpu-cap nan --mock", 1),
            ("set-policy --epp turbo", 2),
            ("set-policy", 2),
            ("status --once", 2),
            ("daemon --interval --once", 2),
        ] {
            assert_eq!(tool(line), code, "{line}");
            assert_eq!(file(CAP), "450000000", "{line}");
            assert!(!root.join("run").exists(), "{line}");
        }
        assert_eq!(tool("set-policy --epp power --dry-run"), 0);
        assert_eq!(file(EPP_FILE), "performance");

        // The profile set last, also while hot, is the one given back, and never exceeded.
        host(root);
        for (label, profile, milli, ticks, epp, cap) in [
            ("cool", None, "45000", 3, "performance", "450000000"),
            ("hot", None, "82000", 3, "balance_power", "360000000"),
            (
                "new profile while hot",
                Some(("balance_performance", "247000000")),
                "82000",
                3,
                "balance_power",
                "197000000",
            ),
            (
                "cooled down",
                None,
                "60000",
                12,
                "balance_performance",
                "247000000",
            ),
            (
                "slowest profile",
                Some(("power", "247000000")),
                "90000",
                1,
                "power",
                "185000000",
            ),
        ] {
            if let Some((epp, cap)) = profile {
                write(root, EPP_FILE, epp);
                write(root, CAP, cap);
            }
            write(root, CPU, milli);
            let line = format!("daemon --mock --dt 1 --ticks {ticks}");
            assert_eq!(tool(&line), 0, "{label}");
            assert_eq!(
                (file(EPP_FILE).as_str(), file(CAP).as_str()),
                (epp, cap),
                "{label}"
            );
        }

        // A manual policy keeps what the daemon saved.
        host(root);
        write(root, CPU, "82000");
        assert_eq!(tool("daemon --mock --dt 1 --ticks 1"), 0);
        assert_eq!(tool("set-policy --epp power --gpu-cap 200.5 --mock"), 0);
        let saved = state();
        assert_eq!(text_at(Some(&saved), "governor_state").unwrap(), MANUAL);
        assert_eq!(number_at(Some(&saved), "gpu_cap_watts"), Some(200.5));
        assert_eq!(number_at(saved.get("profile"), "gpu_cap"), Some(450.0));
        assert_eq!(file(CAP), "200500000");

        // An NVIDIA GPU is limited and given back with few queries.
        fs::remove_dir_all(root).unwrap();
        write(root, CPU, "82000");
        let gpu = FakeGpu {
            cpu: root.join(CPU),
            started: Instant::now(),
            ticks: Cell::new(0),
            queries: Cell::new(0),
            limit: Cell::new(450.0),
            limit_when_hot: Cell::new(0.0),
        };
        let options = Options {
            root: root.into(),
            ticks: Some(50),
            dt: Some(1.0),
            ..Options::default()
        };
        let mut machine = Machine::new(&options);
        machine.nvidia = Some(&gpu);
        assert_eq!(daemon(machine), 0);
        assert_eq!((gpu.limit_when_hot.get(), gpu.limit.get()), (360.0, 450.0));
        assert!(gpu.queries.get() <= 10, "{} queries", gpu.queries.get());
    }

    #[test]
    fn from_test_power_profiles_and_thermal_governor_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (line, code) in [
            ("--help", 0),
            ("daemon --help", 0),
            ("status --help", 0),
            ("set-policy --help", 0),
            ("invalid-cmd", 2),
        ] {
            let args: Vec<String> = line.split(' ').map(Into::into).collect();
            assert_eq!(main(&args), code, "{line}");
        }
        let run_at = |milli: &str, ticks: u32| {
            write(root, CPU, milli);
            let line = format!("daemon --mock --dt 1 --ticks {ticks} --sysfs-root");
            let mut args: Vec<String> = line.split(' ').map(Into::into).collect();
            args.push(root.display().to_string());
            assert_eq!(main(&args), 0);
            [EPP_FILE, CAP].map(|file| read(root.join(file)).unwrap())
        };
        // Profiles that differ only in the CPU setting keep the GPU limit.
        host(root);
        for epp in ["balance_performance", "performance"].repeat(2) {
            write(root, EPP_FILE, epp);
            assert_eq!(run_at("82000", 3), ["balance_power", "360000000"], "{epp}");
        }
        assert_eq!(run_at("60000", 12), ["performance", "450000000"]);
        // The temperature of every GPU counts, also of one without a limit.
        host(root);
        let igpu = "sys/class/drm/card0/device/hwmon/hwmon1/temp1_input";
        write(root, igpu, "82000");
        assert_eq!(run_at("45000", 3), ["balance_power", "360000000"]);
    }

    #[test]
    fn governor_and_readings_match_the_python() {
        let mut governor = Governor {
            state: NORMAL.into(),
            epp: EPP[0].into(),
            gpu_cap: 250.0,
            default_epp: EPP[0].into(),
            default_gpu_cap: 250.0,
            ..Governor::default()
        };
        // Every row is (temperature, state, preference, cap, rate, pid, recovery) as the Python governor returned it.
        let (fast, medium, slow) = ("performance", "balance_performance", "balance_power");
        for row in [
            (60.0, NORMAL, fast, 250.0, 0.0, -23.75, 0.0),
            (74.0, NORMAL, fast, 250.0, 5.6, 9.57, 0.0),
            (76.125, NORMAL, fast, 250.0, 0.85, 3.4, 0.0),
            (79.0, PROACTIVE, medium, 212.0, 1.15, 8.82, 0.0),
            (86.5, EMERGENCY, slow, 187.0, 3.0, 24.5, 0.0),
            (72.0, EMERGENCY, slow, 187.0, -5.8, -15.22, 0.0),
            (69.9, RECOVERING, medium, 225.0, -0.84, -9.09, 2.5),
            (66.0, RECOVERING, medium, 225.0, -1.56, -17.51, 5.0),
            (64.0, RECOVERING, medium, 225.0, -0.8, -19.35, 7.5),
            (63.0, NORMAL, fast, 250.0, -0.4, -20.05, 10.0),
            (75.5, PROACTIVE, slow, 200.0, 5.0, 10.81, 0.0),
        ] {
            governor.update(row.0, 2.5);
            let got = (
                row.0,
                governor.state.as_str(),
                governor.epp.as_str(),
                governor.gpu_cap,
                round(governor.rate_of_rise, 3),
                round(governor.pid_output, 2),
                round(governor.recovery_seconds, 1),
            );
            assert_eq!(got, row);
        }

        for (printed, reading) in [
            ("61, 88.50, 450.00\n50, 1, 2\n", Some([61.0, 88.5, 450.0])),
            ("61, [N/A], 450.00\n", None),
            ("", None),
        ] {
            assert_eq!(nvidia_reading(printed.as_bytes()), reading, "{printed:?}");
        }
        assert_eq!(absolute("/tmp/..").unwrap(), Path::new("/"));
    }
}
