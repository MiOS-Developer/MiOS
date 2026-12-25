// AI-hint: Prints one JSON object with this host's live OS, CPU, GPU, memory, disk, service and served-model state; what cannot be read is null or empty, never invented.
// AI-related: usr/share/mios/mios.toml [verbs.system_status], usr/libexec/mios/mios-windows, mios-llm-light.service
use crate::support::{self, Json};
use std::{
    ffi::CString,
    fs,
    io::Write,
    path::Path,
    sync::mpsc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-system-status", main)];

const MIOS_UNITS: [&str; 5] = [
    "mios-open-webui",
    "mios-hermes-tail",
    "mios-llm-light",
    "mios-pgvector",
    "mios-agent-pipe",
];

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn or_null(value: Option<Json>) -> Json {
    value.unwrap_or(Json::Null)
}

/// Exit code and trimmed stdout; None when the command cannot start or runs past `seconds`.
fn run(argv: &[&str], seconds: u64) -> Option<(i32, String)> {
    let limit = Duration::from_secs(seconds);
    let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
    let (tx, rx) = mpsc::channel();
    // A killed wrapper script can leave a child holding the pipe, which support::run would wait on forever.
    std::thread::spawn(move || {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let _ = tx.send(support::run(&argv, None, Some(limit)));
    });
    let done = rx
        .recv_timeout(limit + Duration::from_millis(250))
        .ok()?
        .ok()?;
    let out = String::from_utf8_lossy(&done.stdout).trim().to_owned();
    (!done.timed_out).then_some((done.code, out))
}

/// Stdout of a command that exited 0, else nothing.
fn stdout_of(argv: &[&str], seconds: u64) -> String {
    run(argv, seconds)
        .filter(|done| done.0 == 0)
        .map_or_else(String::new, |done| done.1)
}

/// Whether this user may execute `file`, so one it may not run does not hide a later one.
fn executable(file: &str) -> bool {
    CString::new(file).is_ok_and(|file| {
        // SAFETY: `file` is a NUL-terminated string that outlives the call.
        unsafe { libc::access(file.as_ptr(), libc::X_OK) == 0 }
    })
}

/// PATH first, then `extra`: the WSL2 GPU tools are not on the default PATH.
fn resolve_bin(name: &str, extra: &[&str]) -> Option<String> {
    let path = std::env::var("PATH").unwrap_or_else(|_| "/bin:/usr/bin".into());
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .chain(extra.iter().copied())
        .map(|dir| format!("{dir}/{name}"))
        .find(|file| Path::new(file).is_file() && executable(file))
}

fn gpu(name: &str, vram_mib: i64, driver: &str, vendor: &str) -> Json {
    dict(vec![
        ("name", text(name)),
        ("vram_mib", Json::Int(vram_mib)),
        ("driver", text(driver)),
        ("vendor", text(vendor)),
    ])
}

fn nvidia_gpus(csv: &str) -> Vec<Json> {
    csv.lines()
        .filter_map(|line| {
            let mut cells = line.split(',').map(str::trim);
            let (name, vram, driver) = (cells.next()?, cells.next()?, cells.next()?);
            Some(gpu(name, vram.parse().ok()?, driver, "nvidia"))
        })
        .collect()
}

fn amd_gpus(csv: &str) -> Vec<Json> {
    csv.lines()
        .skip(1)
        .filter_map(|line| {
            let mut cells = line.split(',').map(str::trim);
            let (name, bytes) = (cells.next()?, cells.next()?.parse::<u64>().ok()?);
            Some(gpu(name, (bytes >> 20) as i64, "amdgpu", "amd"))
        })
        .collect()
}

fn probe_gpu() -> Json {
    let mut found = Vec::new();
    if let Some(tool) = resolve_bin(
        "nvidia-smi",
        &["/usr/lib/wsl/lib", "/usr/bin", "/usr/local/bin"],
    ) {
        let query = "--query-gpu=name,memory.total,driver_version";
        found = nvidia_gpus(&stdout_of(
            &[&tool, query, "--format=csv,noheader,nounits"],
            8,
        ));
    }
    if found.is_empty() {
        if let Some(tool) = resolve_bin("rocm-smi", &["/opt/rocm/bin", "/usr/bin"]) {
            found = amd_gpus(&stdout_of(&[&tool, "--showmeminfo", "vram", "--csv"], 8));
        }
    }
    Json::List(found)
}

fn probe_cpu() -> Json {
    // SAFETY: sysconf takes no pointer and only reads system configuration.
    let online = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    let cores = (online > 0).then_some(online);
    let model = fs::read_to_string("/proc/cpuinfo").ok().and_then(|info| {
        let line = info
            .lines()
            .find(|line| line.to_lowercase().starts_with("model name"))?;
        Some(text(line.split_once(':')?.1.trim()))
    });
    let mut load = [0f64; 3];
    // SAFETY: getloadavg writes at most the three values the array holds.
    let known = unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } == 3;
    let rounded = |value: f64, places| {
        let shown = format!("{value:.places$}").parse().ok();
        or_null(shown.filter(|_| known).map(Json::Float))
    };
    let share = cores.map(|cores| rounded(100.0 * load[0] / cores as f64, 1));
    dict(vec![
        ("model", or_null(model)),
        ("cores", or_null(cores.map(Json::Int))),
        ("load_1m", rounded(load[0], 2)),
        ("load_5m", rounded(load[1], 2)),
        ("load_15m", rounded(load[2], 2)),
        ("load_pct_of_cores", or_null(share)),
    ])
}

fn memory(meminfo: Option<&str>) -> Json {
    let mib = |key: &str| {
        let row = meminfo?
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|row| row.0 == key);
        let kib = row.and_then(|row| row.1.split_whitespace().next()?.parse::<i64>().ok());
        Some(kib.unwrap_or(0) / 1024)
    };
    let (total, available) = (mib("MemTotal"), mib("MemAvailable"));
    let used = total
        .zip(available)
        .filter(|(total, available)| *total != 0 && *available != 0)
        .map(|(total, available)| total - available);
    let int = |value: Option<i64>| or_null(value.map(Json::Int));
    dict(vec![
        ("total_mib", int(total)),
        ("used_mib", int(used)),
        ("available_mib", int(available)),
        ("swap_total_mib", int(mib("SwapTotal"))),
    ])
}

fn disks(df: &str) -> Json {
    let row = |line: &str| {
        let cells: Vec<&str> = line.split_whitespace().collect();
        let keys = ["mount", "total", "used", "available", "pct"];
        (cells.len() >= keys.len())
            .then(|| dict(keys.into_iter().zip(cells.into_iter().map(text)).collect()))
    };
    Json::List(df.lines().skip(1).filter_map(row).collect())
}

fn probe_disk() -> Json {
    let fields = "--output=target,size,used,avail,pcent";
    disks(&stdout_of(
        &[
            "df", "-h", fields, "-x", "tmpfs", "-x", "devtmpfs", "-x", "overlay",
        ],
        8,
    ))
}

/// `states` is what `systemctl is-active` printed for MIOS_UNITS, one line each.
fn mios_states(states: &str) -> Json {
    let mut states = states.lines();
    let state = |unit| {
        let state = states.next().filter(|state| !state.is_empty());
        (unit, text(state.unwrap_or("unknown")))
    };
    dict(MIOS_UNITS.into_iter().map(state).collect())
}

fn probe_services() -> Json {
    let failed = stdout_of(&["systemctl", "--failed", "--no-legend", "--plain"], 8);
    let failed = failed
        .lines()
        .filter_map(|line| line.split_whitespace().next().map(text));
    let active = stdout_of(
        &[
            "systemctl",
            "list-units",
            "--type=service",
            "--state=active",
            "--no-legend",
            "--plain",
        ],
        8,
    );
    let active = active.lines().filter(|line| !line.trim().is_empty());
    let units = MIOS_UNITS.map(|unit| format!("{unit}.service"));
    let mut argv = vec!["systemctl", "is-active"];
    argv.extend(units.iter().map(String::as_str));
    // is-active exits non-zero as soon as one unit is down, so its exit code says nothing here.
    let states = run(&argv, 8).map_or_else(String::new, |done| done.1);
    dict(vec![
        ("failed", Json::List(failed.collect())),
        ("active_count", Json::Int(active.count() as i64)),
        ("mios", mios_states(&states)),
    ])
}

fn models(port: &str) -> support::Outcome<Vec<Json>> {
    let url = format!("http://localhost:{port}/v1/models");
    // support::http would send this loopback request to the proxy named by HTTPS_PROXY or ALL_PROXY.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .proxy(None)
        .build()
        .into();
    let reply = agent.get(&url).call()?.body_mut().read_to_vec()?;
    let reply = Json::parse(std::str::from_utf8(&reply)?)?;
    let Some(Json::List(rows)) = reply.get("data") else {
        return Ok(Vec::new());
    };
    let ids = rows.iter().filter_map(|row| row.get("id")?.as_str());
    let ids = ids.filter(|id| !id.is_empty());
    Ok(ids.map(|id| dict(vec![("model", text(id))])).collect())
}

fn uptime() -> Option<Json> {
    let uptime = fs::read_to_string("/proc/uptime").ok()?;
    let seconds: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    Some(Json::Int(seconds as i64))
}

/// The value of the first line that starts with `key` and has an `=`.
fn setting<'a>(file: &'a str, key: &str) -> Option<&'a str> {
    file.lines()
        .map(str::trim)
        .filter(|line| line.starts_with(key))
        .find_map(|line| Some(line.split_once('=')?.1.trim()))
}

/// The last line printed, if it names Windows.
fn windows_caption(out: &str) -> Option<&str> {
    out.lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .filter(|line| line.to_lowercase().contains("windows"))
}

/// `read` gives a file's text and `env` a variable's value, each empty when absent; `bridge` is mios-windows.
fn probe_os(
    read: impl Fn(&str) -> String,
    env: impl Fn(&str) -> String,
    bridge: Option<String>,
) -> Json {
    let release = read("/etc/os-release");
    let distro = setting(&release, "PRETTY_NAME=").map(|name| text(name.trim_matches('"')));
    let uname = stdout_of(&["uname", "-rm"], 3);
    let mut uname = uname.split_whitespace().map(text);
    let kernel = read("/proc/version").to_lowercase();
    let is_wsl = kernel.contains("microsoft") || kernel.contains("wsl");
    let (mut wsl_distro, mut windows_host) = (None, None);
    if is_wsl {
        let named = env("WSL_DISTRO_NAME");
        wsl_distro = [
            setting(&read("/etc/wsl.conf"), "hostname").unwrap_or_default(),
            named.trim(),
        ]
        .into_iter()
        .find(|name| !name.is_empty())
        .map(text);
        // The host's own caption: the kernel's "NT 10.0" would read as Windows 10 on every release.
        let script = "try { $o=Get-CimInstance Win32_OperatingSystem; \
                      \"$($o.Caption) $($o.Version)\" } catch { '' }";
        windows_host = bridge
            .and_then(|bridge| run(&[&bridge, "ps", script], 6))
            .and_then(|done| windows_caption(&done.1).map(text));
    }
    dict(vec![
        ("distro", or_null(distro)),
        ("kernel", or_null(uname.next())),
        ("arch", or_null(uname.next())),
        ("is_wsl", Json::Bool(is_wsl)),
        ("wsl_distro", or_null(wsl_distro)),
        ("windows_host", or_null(windows_host)),
    ])
}

fn status() -> Json {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let os = probe_os(
        |path| fs::read_to_string(path).unwrap_or_default(),
        |name| std::env::var(name).unwrap_or_default(),
        resolve_bin(
            "mios-windows",
            &["/usr/local/sbin", "/usr/libexec/mios", "/usr/local/bin"],
        ),
    );
    let port = std::env::var("MIOS_PORTS_LLM_LIGHT").unwrap_or_else(|_| "8500".into());
    dict(vec![
        ("ts", Json::Float(now.unwrap_or_default().as_secs_f64())),
        ("uptime_s", or_null(uptime())),
        ("os", os),
        ("cpu", probe_cpu()),
        ("gpu", probe_gpu()),
        (
            "memory",
            memory(fs::read_to_string("/proc/meminfo").ok().as_deref()),
        ),
        ("disk", probe_disk()),
        ("services", probe_services()),
        ("models", Json::List(models(&port).unwrap_or_default())),
    ])
}

fn main(_: &[String]) -> i32 {
    support::quiet_pipe();
    let mut out = std::io::stdout();
    let written = out.write_all(status().compact(false, true).as_bytes());
    i32::from(written.and_then(|()| out.flush()).is_err())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_status_reads_what_its_probes_print() {
        let nvidia = "NVIDIA GeForce RTX 4090, 24564, 566.36\nTesla é, [N/A], 1\nshort, 5";
        let amd = "device,VRAM Total Memory (B),Used\ncard0,17163091968,27000832\ncard1,N/A,1";
        let meminfo = "MemTotal: 16384000 kB\nMemAvailable: 8192000 kB\nSwapTotal: 0 kB\n";
        let caption = "warning\r\nMicrosoft Windows 11 Pro 10.0.26100\r\n\r\n";
        let wsl = "Linux version 6.18-microsoft-standard-WSL2";
        let fedora = "Linux version 6.18.0-1.fc44.x86_64";
        // Kernel and architecture are left out: they come from the machine running the test.
        let os = |version: &str, conf: &str, named: &str| {
            let read = |path: &str| match path {
                "/proc/version" => version.to_owned(),
                "/etc/wsl.conf" => conf.to_owned(),
                "/etc/os-release" => "ID=mios\nPRETTY_NAME=\"MiOS 0.3.0\"\n".to_owned(),
                _ => String::new(),
            };
            let env = |name: &str| match name {
                "WSL_DISTRO_NAME" => named.to_owned(),
                _ => String::new(),
            };
            let os = probe_os(read, env, None);
            let fields = ["is_wsl", "wsl_distro", "distro", "windows_host"];
            Json::List(fields.map(|key| os.get(key).unwrap().clone()).to_vec())
        };
        for (label, value, expected) in [
            (
                "nvidia, skipping unreadable sizes",
                Json::List(nvidia_gpus(nvidia)),
                r#"[{"name":"NVIDIA GeForce RTX 4090","vram_mib":24564,"driver":"566.36","vendor":"nvidia"}]"#,
            ),
            (
                "amd, skipping unreadable sizes",
                Json::List(amd_gpus(amd)),
                r#"[{"name":"card0","vram_mib":16368,"driver":"amdgpu","vendor":"amd"}]"#,
            ),
            (
                "memory",
                memory(Some(meminfo)),
                r#"{"total_mib":16000,"used_mib":8000,"available_mib":8000,"swap_total_mib":0}"#,
            ),
            (
                "memory without MemAvailable",
                memory(Some("MemTotal: 2048 kB\n")),
                r#"{"total_mib":2,"used_mib":null,"available_mib":0,"swap_total_mib":0}"#,
            ),
            (
                "unreadable memory",
                memory(None),
                r#"{"total_mib":null,"used_mib":null,"available_mib":null,"swap_total_mib":null}"#,
            ),
            (
                "missing unit states",
                mios_states("active\ninactive\nactivating"),
                r#"{"mios-open-webui":"active","mios-hermes-tail":"inactive","mios-llm-light":"activating","mios-pgvector":"unknown","mios-agent-pipe":"unknown"}"#,
            ),
            (
                "last line names Windows",
                or_null(windows_caption(caption).map(text)),
                r#""Microsoft Windows 11 Pro 10.0.26100""#,
            ),
            (
                "last line is an error",
                or_null(windows_caption("Windows\nssh: no route").map(text)),
                "null",
            ),
            (
                "indented setting",
                or_null(setting("[network]\n hostname = blade \n", "hostname").map(text)),
                r#""blade""#,
            ),
            (
                "WSL guest without a hostname",
                os(wsl, "[boot]\nsystemd=true\n", " podman-MiOS-DEV "),
                r#"[true,"podman-MiOS-DEV","MiOS 0.3.0",null]"#,
            ),
            (
                "WSL guest with an empty hostname",
                os(wsl, "hostname=\n", "podman-MiOS-DEV"),
                r#"[true,"podman-MiOS-DEV","MiOS 0.3.0",null]"#,
            ),
            (
                "WSL guest with a hostname",
                os(wsl, "[network]\nhostname=blade\n", "podman"),
                r#"[true,"blade","MiOS 0.3.0",null]"#,
            ),
            (
                "WSL guest without any name",
                os(wsl, "", ""),
                r#"[true,null,"MiOS 0.3.0",null]"#,
            ),
            (
                "not a WSL guest",
                os(fedora, "hostname=blade\n", "podman"),
                r#"[false,null,"MiOS 0.3.0",null]"#,
            ),
        ] {
            assert_eq!(value.compact(false, true), expected, "{label}");
        }
    }

    #[test]
    fn system_status_probes_are_bounded_and_failures_give_nothing() {
        // The child left on the pipe must not hold the probe past its limit.
        let begun = std::time::Instant::now();
        assert_eq!(run(&["sh", "-c", "sleep 4 & wait"], 1), None);
        assert!(begun.elapsed() < Duration::from_secs(3));
        assert_eq!(run(&["/no/such/program"], 1), None);

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port().to_string();
        let worker = std::thread::spawn(move || {
            for (code, body) in [
                (200, r#"{"data":[{"id":"mios-a"},{"id":""},{}]}"#),
                (500, r#"{"data":[{"id":"x"}]}"#),
            ] {
                let reply = tiny_http::Response::from_string(body).with_status_code(code);
                server.recv().unwrap().respond(reply).unwrap();
            }
        });
        let served = Json::List(models(&port).unwrap());
        assert_eq!(served.compact(false, true), r#"[{"model":"mios-a"}]"#);
        assert!(models(&port).is_err());
        worker.join().unwrap();
    }

    #[test]
    fn the_live_status_has_every_part() {
        let found = status();
        for part in ["os", "cpu", "memory", "services"] {
            assert!(matches!(found.get(part), Some(Json::Dict(_))), "{part}");
        }
    }
}
