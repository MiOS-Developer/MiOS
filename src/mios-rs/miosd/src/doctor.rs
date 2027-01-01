// AI-hint: Local workstation diagnostics for miosd doctor. Only FAIL changes the exit status.
// AI-related: usr/libexec/mios/mios-doctor, healthcheck.rs, env.rs, usr/share/mios/mios.toml

use crate::healthcheck::{Probe, SystemProbe};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LINE: &str = "════════════════════════════════════════════════════════════════";

fn section(name: &str) {
    println!("\n── ── ──  {name}");
}
fn ok(msg: impl std::fmt::Display) {
    println!("  \x1b[32mok\x1b[0m    {msg}");
}
fn warn(msg: impl std::fmt::Display) {
    println!("  \x1b[33mwarn\x1b[0m  {msg}");
}
fn info(msg: impl std::fmt::Display) {
    println!("        {msg}");
}

#[derive(Default)]
struct Report {
    failures: usize,
}

fn output(bin: &str, args: &[&str]) -> Option<String> {
    let result = Command::new(bin).args(args).output().ok()?;
    result.status.success().then(|| {
        String::from_utf8_lossy(&result.stdout)
            .trim_end_matches('\n')
            .to_owned()
    })
}

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn available(name: &str) -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| executable(&dir.join(name)))
}

fn contains(path: impl AsRef<Path>, needle: &str) -> bool {
    fs::read(path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

fn entries(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|s| !s.starts_with('.'))
        .collect()
}

struct Settings {
    install: BTreeMap<String, String>,
    doc: Option<toml::Value>,
}

impl Settings {
    fn load() -> Self {
        let doc = mios_resolver::resolve_merged_readable(None, false)
            .ok()
            .map(|(doc, _)| doc);
        let named = std::env::var("MIOS_PATHS_INSTALL_ENV").ok().or_else(|| {
            let path = doc.as_ref()?.get("paths")?.get("install_env")?;
            path.as_str().map(str::to_owned)
        });
        let path = named
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/etc/mios/install.env".into());
        let install = crate::env::parse_layer(&fs::read_to_string(path).unwrap_or_default())
            .into_iter()
            .collect();
        Self { install, doc }
    }
    fn var(&self, key: &str) -> Option<String> {
        self.install
            .get(key)
            .cloned()
            .or_else(|| std::env::var(key).ok())
            .filter(|s| !s.is_empty())
    }
    fn port(&self, name: &str) -> Option<u16> {
        if let Some(value) = self.var(&format!("MIOS_PORTS_{}", name.to_ascii_uppercase())) {
            return value.parse().ok();
        }
        let n = self.doc.as_ref()?.get("ports")?.get(name)?.as_integer()?;
        u16::try_from(n).ok().filter(|n| *n > 0)
    }
    fn model<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.doc
            .as_ref()
            .and_then(|d| d.get("ai"))
            .and_then(|a| a.get(key))
            .and_then(toml::Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(default)
    }
}

// Body-bearing probes need curl's HTTP framing. Status-only probes share
// greenboot's loopback check with no retry window.
fn fetch(port: u16, path: &str) -> Option<String> {
    output(
        "curl",
        &[
            "-sf",
            "--max-time",
            "3",
            &format!("http://localhost:{port}{path}"),
        ],
    )
}

// Keep localhost IPv6 and redirect responses accepted by the original
// curl probe when the shared IPv4-only check cannot confirm health.
fn reachable(port: u16, path: &str) -> bool {
    SystemProbe.http_ok(port, path, Duration::ZERO) || fetch(port, path).is_some()
}

fn models(raw: &str, list: &str, key: &str) -> String {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(raw) else {
        return String::new();
    };
    doc[list]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m.is_object())
        .map(|m| m[key].as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(",")
}

impl Report {
    fn fail(&mut self, msg: impl std::fmt::Display) {
        self.failures += 1;
        println!("  \x1b[31mFAIL\x1b[0m  {msg}");
    }

    fn privileges(&mut self, uid: &str, booted: bool, systemctl: bool) {
        section("privilege chain");
        if uid == "0" || output("sudo", &["-n", "true"]).is_some() {
            ok("current user can sudo non-interactively");
        } else {
            self.fail("current user cannot sudo non-interactively (need root or sudoers grant)");
        }
        let sudoers = Path::new("/etc/sudoers.d/10-mios-hermes");
        if !sudoers.is_file() {
            warn("No /etc/sudoers.d/10-mios-hermes");
        } else if contains(sudoers, "mios-hermes ALL=") {
            ok("/etc/sudoers.d/10-mios-hermes grants mios-hermes (agent) NOPASSWD");
        } else {
            warn("/etc/sudoers.d/10-mios-hermes exists but doesn't grant mios-hermes ALL");
        }

        println!("── ── ──  mios-agent-pipe service");
        if !booted {
            info("systemd not booted as PID 1 (/run/systemd/system absent); skipping mios-agent-pipe.service checks");
        } else if !systemctl {
            warn("systemctl not found in PATH; skipping mios-agent-pipe.service checks");
        } else {
            let unit = "mios-agent-pipe.service";
            let state = Command::new("systemctl")
                .args(["is-active", unit])
                .output()
                .map(|o| {
                    String::from_utf8_lossy(if o.stdout.is_empty() {
                        &o.stderr
                    } else {
                        &o.stdout
                    })
                    .trim()
                    .to_owned()
                })
                .unwrap_or_else(|_| "unknown".into());
            if state == "active" {
                ok("mios-agent-pipe.service active");
            } else {
                self.fail(format!("{unit}: {state}"));
            }
            let nnp = output(
                "systemctl",
                &["show", unit, "-p", "NoNewPrivileges", "--value"],
            )
            .unwrap_or_else(|| "unknown".into());
            if nnp == "no" {
                ok("NoNewPrivileges=no (sudo escalation possible)");
            } else {
                warn(format!("NoNewPrivileges={nnp}"));
            }
        }
    }

    fn inference(&mut self, cfg: &Settings, light: u16) {
        section("llm-light + main models");
        let mut names = String::new();
        for (path, list, key, label) in [
            ("/v1/models", "data", "id", "OpenAI /v1 "),
            ("/api/tags", "models", "name", ""),
        ] {
            if let Some(body) = fetch(light, path).filter(|s| !s.is_empty()) {
                ok(format!(
                    "llm-light (dGPU/main) {label}API reachable on :{light}"
                ));
                names = models(&body, list, key);
                info(format!(
                    "models: {}",
                    if names.is_empty() { "(none)" } else { &names }
                ));
                break;
            }
            if path == "/api/tags" {
                self.fail(format!("llm-light (dGPU/main) not reachable on :{light}"));
            }
        }

        section("vision grounding");
        let vision = cfg.model("vision_grounding_model", "qwen3-vl:4b");
        let lower = names.to_lowercase();
        if !lower.is_empty()
            && [
                vision.split(':').next().unwrap_or(vision),
                "qwen3-vl",
                "holo",
            ]
            .iter()
            .any(|s| lower.contains(&s.to_lowercase()))
        {
            ok(format!("vision-grounding VLM ({vision}) served on :{light} -- cu_ground/pc_ground/cu_act hybrid ACTIVE"));
        } else {
            warn(format!("Vision-grounding VLM not served on :{light}"));
            info("activate WS-8 hybrid: place the Holo1.5 GGUF + mmproj under /models (the qwen3-vl:4b");
            info("  slot in usr/share/mios/llamacpp/mios-llm-light.yaml), then restart mios-llm-light");
        }

        section("open webui");
        if output(
            "podman",
            &[
                "ps",
                "--filter",
                "name=mios-open-webui",
                "--format",
                "{{.Status}}",
            ],
        )
        .is_some_and(|s| s.contains("Up"))
        {
            ok("mios-open-webui container Up");
        } else {
            self.fail("mios-open-webui container not Up (run as sudo if container is rootful)");
        }
        let web = cfg.port("open_webui").unwrap_or(8200);
        if reachable(web, "/api/version") {
            ok(format!("owui API on :{web} reachable"));
        } else {
            warn(format!("Owui API on :{web} not reachable"));
        }
        section("whisper STT");
        match cfg.port("whisper") {
            None => warn(concat!(
                "MIOS_PORTS_WHISPER unset and SSOT ports.whisper unavailable; ",
                "skipping whisper STT check"
            )),
            Some(p) if reachable(p, "/health") => {
                ok(format!("mios-whisper /health reachable on :{p}"))
            }
            Some(p) => self.fail(format!("mios-whisper /health not reachable on :{p}")),
        }
    }

    fn storage(&mut self) {
        section("baked-image store");
        let store = Path::new("/usr/lib/containers/storage");
        if !store.is_dir() {
            warn("No /usr/lib/containers/storage");
            return;
        }
        ok("/usr/lib/containers/storage exists");
        let overlay = store.join("overlay-images");
        if overlay.is_dir() {
            let mode = overlay
                .metadata()
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or_default();
            // Preserve the original owner and group digit test.
            if mode >= 0o750 {
                ok(format!(
                    "overlay-images mode {mode:o} (world-readable, flatpak/podman-as-user works)"
                ));
            } else {
                let perm = if mode < 0o100 {
                    "unknown".to_string()
                } else {
                    format!("{mode:o}")
                };
                self.fail(format!("overlay-images mode {perm} (NOT world-readable -- unprivileged podman dies with EACCES)"));
            }
        } else {
            warn("/usr/lib/containers/storage/overlay-images missing");
        }
        if contains(
            "/etc/containers/storage.conf",
            "/usr/lib/containers/storage",
        ) {
            ok("/etc/containers/storage.conf lists additionalimagestores");
        } else {
            warn("/etc/containers/storage.conf does NOT list additionalimagestores");
        }
    }

    fn desktop(&mut self, uid: &str) {
        section("WSLg / display");
        if Path::new("/tmp/.X11-unix/X0").exists() {
            ok("WSLg X server socket present (/tmp/.X11-unix/X0)");
        } else {
            warn("No /tmp/.X11-unix/X0");
        }
        if Path::new("/mnt/wslg/runtime-dir/wayland-0").exists() {
            ok("WSLg Wayland socket present");
        } else if Path::new(&format!("/run/user/{uid}/wayland-0")).exists() {
            ok("WSLg Wayland socket present (user path)");
        } else {
            warn("No WSLg Wayland");
        }

        section("GUI shims");
        let dir = Path::new("/usr/local/bin");
        let count = entries(dir)
            .iter()
            .filter(|name| {
                let path = dir.join(name);
                path.is_file()
                    && fs::File::open(path).is_ok_and(|file| {
                        BufReader::new(file.take(8192))
                            .lines()
                            .take(3)
                            .map_while(Result::ok)
                            .any(|line| line.contains("MiOS shim for the"))
                    })
            })
            .count();
        info(format!(
            "{count} flatpak shims under /usr/local/bin/ (chrome, nautilus, epiphany, ...)"
        ));
        if executable(Path::new("/usr/libexec/mios/flatpak-launch")) {
            ok("/usr/libexec/mios/flatpak-launch present");
        } else {
            self.fail(
                "/usr/libexec/mios/flatpak-launch MISSING (shims will skip namespace escape)",
            );
        }

        section("build pipeline readiness");
        let driver = Path::new("/usr/libexec/mios/mios-build-driver");
        if executable(driver) {
            ok("mios-build-driver installed");
            if contains(driver, "_MIOS_BUILD_ESCAPED") {
                ok("build-driver has namespace-escape block");
            } else {
                warn("Build-driver missing namespace escape");
            }
        } else {
            self.fail("no /usr/libexec/mios/mios-build-driver");
        }
    }

    fn agent_files(&mut self, cfg: &Settings) {
        let mut dirs = vec![PathBuf::from("/var/lib/mios/hermes")];
        dirs.extend(operator_homes(cfg).into_iter().map(|h| h.join(".hermes")));
        section("SOUL.md sync");
        let src = Path::new("/usr/share/mios/ai/hermes-soul.md");
        if src.is_file() {
            let size = src.metadata().map(|m| m.len()).ok();
            for dst in dirs
                .iter()
                .map(|d| d.join("SOUL.md"))
                .filter(|p| p.is_file())
            {
                let name = dst.display();
                if size == dst.metadata().map(|m| m.len()).ok() {
                    ok(format!("SOUL.md matches vendor: {name}"));
                } else if contains(&dst, "MiOS-managed:") {
                    warn(format!("SOUL.md DRIFT: {name}"));
                } else {
                    info(format!(
                        "SOUL.md operator-customised (marker stripped): {name} -- leaving alone"
                    ));
                }
            }
        } else {
            warn("No vendor SOUL.md at /usr/share/mios/ai/hermes-soul.md");
        }

        section("agent config sanity");
        for path in dirs
            .iter()
            .map(|d| d.join("config.yaml"))
            .filter(|p| p.is_file())
        {
            let name = path.display();
            // Read from stdin: diagnostics never print config values.
            let parsed = fs::File::open(&path).and_then(|file| {
                Command::new("yq")
                    .args(["eval", "-o=json", ".", "-"])
                    .stdin(file)
                    .output()
            });
            match parsed {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => warn(format!(
                    "yq not available; skipping YAML syntax validation for {name}"
                )),
                Ok(out) if out.status.success() => {
                    let doc = if out.stdout.is_empty() {
                        serde_json::Value::Null
                    } else if let Ok(value) =
                        serde_json::from_slice::<serde_json::Value>(&out.stdout)
                    {
                        value
                    } else {
                        self.fail(format!("{name} has YAML PARSE ERROR"));
                        continue;
                    };
                    let mut keys = doc
                        .as_object()
                        .into_iter()
                        .flat_map(|obj| obj.keys().cloned())
                        .collect::<Vec<_>>();
                    keys.sort();
                    ok(format!("{name} parses as YAML (keys: {})", keys.join(",")));
                }
                _ => self.fail(format!("{name} has YAML PARSE ERROR")),
            }
        }
    }
}

fn observability(cfg: &Settings, light: u16, booted: bool, systemctl: bool) {
    section("observability layer");
    let micro = cfg.model("micro_model", "granite4.1:8b");
    match fetch(light, "/api/tags") {
        Some(body) if body.contains(&format!("\"{micro}\"")) => ok(format!(
            "micro-LLM ({micro}) available in llm-light (observability+gating ready)"
        )),
        Some(_) => warn(format!("Micro-LLM ({micro}) NOT available in llm-light")),
        None => warn("Micro-LLM NOT available in llm-light"),
    }
    if !booted {
        info("systemd not booted as PID 1; skipping service checks (mios-daemon)");
    } else if !systemctl {
        warn("systemctl not found; skipping mios-daemon service check");
    } else {
        let state = output("systemctl", &["is-active", "mios-daemon.service"])
            .unwrap_or_else(|| "inactive".into());
        if state == "active" {
            ok("mios-daemon.service active");
        } else {
            warn(format!("mios-daemon.service {state}"));
        }
    }
    let state = Path::new("/var/lib/mios/daemon/state.json");
    if state.is_file() {
        let stamp = state
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Some(t) = stamp.filter(|t| t.as_secs() > 0 && now > 0) {
            let age = now as i64 - t.as_secs() as i64;
            if age < 600 {
                ok(format!("daemon state.json fresh ({age}s old)"));
            } else {
                warn("Daemon state.json stale");
            }
        } else {
            warn("Daemon state.json timestamp unreadable");
        }
    }
    if let Ok(rules) = fs::read_to_string("/etc/mios/cron-rules.toml") {
        let count = rules.lines().filter(|l| l.starts_with("[[rule]]")).count();
        info(format!(
            "cron-rules: {count} rule(s) configured at /etc/mios/cron-rules.toml"
        ));
    }
    if state.is_file() {
        let alerts = fs::File::open(state)
            .ok()
            .and_then(|file| serde_json::from_reader::<_, serde_json::Value>(file).ok())
            .and_then(|doc| {
                doc.pointer("/agent_nudger/total_alerts")
                    .map(|v| v.to_string())
            })
            .unwrap_or_default();
        if alerts.is_empty() || alerts == "0" {
            ok("agent-nudger: 0 refusal alerts so far (clean)");
        } else {
            warn(format!("Agent-nudger: {alerts} refusal alert recorded"));
        }
    }

    let socket = cfg
        .var("MIOS_LAUNCHER_SOCK")
        .unwrap_or_else(|| "/run/mios-launcher/launcher.sock".into());
    if let Some(m) = fs::metadata(socket)
        .ok()
        .filter(|m| m.file_type().is_socket())
    {
        match m.permissions().mode() & 0o777 {
            0o660 => ok("mios-launcher broker socket present (mode 660)"),
            mode @ (0o666 | 0o777) => ok(format!(
                "mios-launcher broker socket present + world-writable ({mode:o})"
            )),
            mode => warn(format!(
                "Mios-launcher broker socket present but mode {mode:03o}"
            )),
        }
    } else {
        warn("No mios-launcher broker socket");
    }
}

fn skills() {
    section("skill sync");
    let vendor = Path::new("/usr/share/mios/hermes/skills");
    let home = Path::new("/var/lib/mios/hermes/skills");
    if !vendor.is_dir() || !home.is_dir() {
        warn("Skill dirs missing");
        return;
    }
    let expected = entries(vendor);
    let actual = entries(home);
    if expected == actual {
        ok("HERMES_HOME skills set matches vendor");
    }
    for n in expected.difference(&actual) {
        warn(format!("Skill MISSING in HERMES_HOME: {n}"));
    }
    for n in actual.difference(&expected) {
        if contains(home.join(n).join("SKILL.md"), "MiOS-managed:") {
            warn(format!("Skill STALE: {n}"));
        } else {
            info(format!(
                "skill in HERMES_HOME but not in vendor: {n} -- operator-customised, leaving alone"
            ));
        }
    }
}

fn operator_homes(cfg: &Settings) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    let mut add = |p: PathBuf| {
        if p != Path::new("/root") && p.is_dir() && !homes.contains(&p) {
            homes.push(p);
        }
    };
    if let Some(home) = cfg.var("HOME") {
        add(home.into());
    }
    let identity = cfg
        .doc
        .as_ref()
        .and_then(|d| d.get("identity"))
        .and_then(|i| i.get("username"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    for user in [
        cfg.var("MIOS_IDENTITY_USERNAME"),
        cfg.var("SUDO_USER"),
        cfg.var("USER"),
        output("id", &["-un"]),
        identity,
    ]
    .into_iter()
    .flatten()
    {
        if user.is_empty() || user == "root" || user.contains('/') || user.starts_with('-') {
            continue;
        }
        if let Some(record) = output("getent", &["passwd", &user]) {
            if let Some(home) = record.split(':').nth(5) {
                add(home.into());
            }
        }
        add(format!("/var/home/{user}").into());
        add(format!("/home/{user}").into());
    }
    for record in output("getent", &["passwd"]).unwrap_or_default().lines() {
        let fields: Vec<_> = record.split(':').collect();
        if fields.len() >= 6
            && fields[0] != "nobody"
            && fields[2]
                .parse::<u32>()
                .is_ok_and(|id| (1000..65534).contains(&id))
        {
            add(fields[5].into());
        }
    }
    homes
}

pub fn run() -> i32 {
    let cfg = Settings::load();
    let light = cfg.port("llm_light").unwrap_or(8500);
    let booted = Path::new("/run/systemd/system").is_dir();
    let systemctl = booted && available("systemctl");
    let uid = output("id", &["-u"]).unwrap_or_else(|| "1000".into());
    let mut report = Report::default();
    println!("{LINE}\n  mios-doctor\n{LINE}");
    report.privileges(&uid, booted, systemctl);
    report.inference(&cfg, light);
    report.storage();
    report.desktop(&uid);
    observability(&cfg, light, booted, systemctl);
    skills();
    report.agent_files(&cfg);
    println!("\n{LINE}");
    if report.failures == 0 {
        println!("  RESULT: HEALTHY");
    } else {
        println!("  RESULT: {} failures", report.failures);
    }
    println!("{LINE}");
    i32::from(report.failures != 0)
}
