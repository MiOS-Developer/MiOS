// AI-hint: The stand-in machine of the RDP tests: programs whose answers come from the test itself, a firewalld, a settings reader, and `mios-rdp` run between them.
// AI-related: src/mios-rs/mios-tests/src/remote_desktop_streaming.rs, usr/libexec/mios/mios-rdp
use crate::support::*;
use serde_json::{from_str, json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

pub type Res<T> = Result<T, Box<dyn Error>>;
/// The exit code and what is printed.
pub type Reply = (i32, String);
type Answer = Arc<dyn Fn(&Call, &[Call]) -> Reply + Send + Sync>;

/// One start of a stand-in program.
#[derive(Clone, Debug)]
pub struct Call {
    pub tool: String,
    pub args: Vec<String>,
    /// The line it read, for a program that asks for one.
    pub line: String,
    /// HYPRLAND_INSTANCE_SIGNATURE and WAYLAND_DISPLAY.
    pub session: (String, String),
}

#[derive(Default)]
struct Shared {
    answers: Mutex<HashMap<String, Answer>>,
    calls: Mutex<Vec<Call>>,
    settings: Mutex<BTreeMap<String, Value>>,
    closed: AtomicBool,
}

/// A folder of stand-in programs. Each is a script that asks this process what to print and how to exit, so what they know of each other is plain data here.
pub struct Stage {
    dir: tempfile::TempDir,
    port: u16,
    shared: Arc<Shared>,
}

pub fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}
pub fn uid() -> u32 {
    fs::metadata("/proc/self").unwrap().uid()
}
pub fn me() -> String {
    let name = run("id").args(["-un"]).ok().unwrap();
    name.trim().to_string()
}
pub fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
pub fn until(what: &str, mut met: impl FnMut() -> bool) -> Check {
    let start = Instant::now();
    while !met() {
        if start.elapsed() > Duration::from_secs(25) {
            return Err(format!("never happened: {what}").into());
        }
        thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

/// This checkout's miosd as one program, for a script that calls `miosd run TOOL`.
pub fn miosd_in(dir: &Path) -> PathBuf {
    let own = |name: &str| format!("{name}='{}'", std::env::var(name).unwrap_or_default());
    let (bin, built) = (own("MIOS_MIOSD_BIN"), own("MIOS_NATIVE_BIN_DIR"));
    let start = repo().join("tools/lib/miosd.sh");
    let script = format!(
        "#!/bin/bash\nshift\n{bin} {built} exec bash '{}' \"$@\"\n",
        start.display()
    );
    stand_in(dir, "miosd", &script)
}

impl Stage {
    pub fn new() -> Stage {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared::default());
        let seen = shared.clone();
        thread::spawn(move || {
            for caller in listener.incoming().flatten() {
                if seen.closed.load(Ordering::Relaxed) {
                    return;
                }
                let seen = seen.clone();
                thread::spawn(move || answer(caller, &seen));
            }
        });
        let dir = tempfile::tempdir().unwrap();
        Stage { dir, port, shared }
    }
    pub fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }
    pub fn text(&self, path: &str) -> String {
        let path = self.at(path);
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }
    pub fn json(&self, path: &str) -> Value {
        from_str(&self.text(path)).unwrap()
    }
    pub fn path(&self) -> String {
        format!("{}:/usr/bin:/bin", self.at("bin").display())
    }

    /// A stand-in program; `answer` gets this call and all earlier ones.
    pub fn program(
        &self,
        name: &str,
        answer: impl Fn(&Call, &[Call]) -> Reply + Send + Sync + 'static,
    ) -> PathBuf {
        self.wrapped(name, "", "", answer)
    }
    /// The same with shell lines before it asks and before it exits.
    pub fn wrapped(
        &self,
        name: &str,
        before: &str,
        after: &str,
        answer: impl Fn(&Call, &[Call]) -> Reply + Send + Sync + 'static,
    ) -> PathBuf {
        lock(&self.shared.answers).insert(name.into(), Arc::new(answer));
        let port = self.port;
        let script = format!(
            r#"#!/bin/bash
LINE=
{before}
exec 3<>/dev/tcp/127.0.0.1/{port}
printf '%s\0' {name} "$HYPRLAND_INSTANCE_SIGNATURE" "$WAYLAND_DISPLAY" "$LINE" "$#" "$@" >&3
IFS= read -r code <&3
cat <&3
exec 3>&-
{after}
exit "$code"
"#
        );
        stand_in(&self.at("bin"), name, &script)
    }
    /// A stand-in program that only prints and exits.
    pub fn says(&self, name: &str, code: i32, out: &str) -> PathBuf {
        let out = out.to_string();
        self.program(name, move |_, _| (code, out.clone()))
    }
    /// The arguments of every call of a program, in order.
    pub fn calls(&self, tool: &str) -> Vec<Vec<String>> {
        let calls = self.all_calls().into_iter();
        calls.filter(|c| c.tool == tool).map(|c| c.args).collect()
    }
    pub fn all_calls(&self) -> Vec<Call> {
        lock(&self.shared.calls).clone()
    }
    pub fn forget_calls(&self) {
        lock(&self.shared.calls).clear();
    }

    /// A machine without a hypervisor that mios-rdp can run on, with nothing set but the operator.
    pub fn machine() -> Stage {
        let stage = Stage::new();
        let shared = stage.shared.clone();
        miosd_in(&stage.at("bin"));
        stage.program("mios-toml-get", move |call, _| {
            let settings = lock(&shared.settings);
            let out = match &call.args[..] {
                [flag, section] if flag == "--section" => {
                    let found = settings.get(section).cloned();
                    found.unwrap_or(json!({})).to_string()
                }
                [table, key, .., last] => match settings.get(&format!("{table}.{key}")) {
                    Some(value) => value.as_str().unwrap().to_string(),
                    None => last.clone(),
                },
                args => args.last().cloned().unwrap_or_default(),
            };
            (0, out + "\n")
        });
        // Nothing here may reach the test machine's own groups, units, journal or tailnet.
        for name in ["groupadd", "gpasswd", "logger", "journalctl"] {
            stage.says(name, 0, "");
        }
        stage.program("systemctl", |call, _| {
            let ask = call.args.iter().any(|a| a == "is-active");
            if ask {
                (3, "inactive\n".into())
            } else {
                (0, String::new())
            }
        });
        stage.says("tailscale", 127, "");
        stage.says("hostname", 0, "mios-test.local\n");
        let addresses = json!([{"ifname": "tailscale0", "addr_info": [{"scope": "global", "local": "100.64.1.1"}]}]);
        stage.says("ip", 0, &format!("{addresses}\n"));
        stage.virt("none", "nat");
        stage
    }
    /// What the machine runs on, and how a WSL guest is connected.
    pub fn virt(&self, kind: &str, wsl: &str) {
        self.says(
            "systemd-detect-virt",
            (kind == "none").into(),
            &format!("{kind}\n"),
        );
        self.says("wslinfo", 0, &format!("{wsl}\n"));
    }
    /// A `[section]`, or the value of a `table.key`.
    pub fn set(&self, name: &str, value: Value) {
        lock(&self.shared.settings).insert(name.into(), value);
    }
    pub fn rdp(&self, args: &[&str]) -> Run {
        run("bash")
            .args([repo().join("usr/libexec/mios/mios-rdp")])
            .args(args)
            .env("PATH", self.path())
            .env("HOME", self.dir.path())
            .env("MIOS_TOML_GET", self.at("bin/mios-toml-get"))
            .env("MIOS_MIOSD_BIN", self.at("bin/miosd"))
            .env("MIOS_PORTS_RDP", "8300")
            .env("MIOS_PORTS_RDP_GNOME", "8340")
            .env("MIOS_GRD_DAEMON", self.at("grd-daemon"))
            .env("MIOS_RDP_NATIVE_DIR", self.at("native"))
            .env("MIOS_RDP_STATE_DIR", self.at("state"))
            .limit(120)
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
        TcpStream::connect(("127.0.0.1", self.port)).ok();
    }
}

fn answer(caller: TcpStream, shared: &Shared) -> Option<()> {
    let mut from = BufReader::new(caller.try_clone().ok()?);
    let mut field = || {
        let mut bytes = Vec::new();
        from.read_until(0, &mut bytes).ok()?;
        (bytes.pop() == Some(0)).then(|| String::from_utf8_lossy(&bytes).into_owned())
    };
    let (tool, session, line) = (field()?, (field()?, field()?), field()?);
    let count: usize = field()?.parse().ok()?;
    let args = (0..count).map(|_| field()).collect::<Option<_>>()?;
    let call = Call {
        tool,
        args,
        line,
        session,
    };
    let program = lock(&shared.answers).get(&call.tool)?.clone();
    let earlier = {
        let mut calls = lock(&shared.calls);
        let earlier = calls.clone();
        calls.push(call.clone());
        earlier
    };
    let (code, out) = program(&call, &earlier);
    (&caller)
        .write_all(format!("{code}\n{out}").as_bytes())
        .ok()
}

/// The openings of one firewalld zone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Zone {
    pub ports: Vec<String>,
    pub services: Vec<String>,
    pub rich: Vec<String>,
}
pub fn zone(ports: &[&str], services: &[&str], rich: &[&str]) -> Zone {
    let own = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
    Zone {
        ports: own(ports),
        services: own(services),
        rich: own(rich),
    }
}

/// A firewalld whose default zone is public.
#[derive(Clone, Default)]
pub struct Firewall {
    pub interfaces: BTreeMap<String, String>,
    pub services: BTreeMap<String, Vec<String>>,
    pub zones: BTreeMap<String, Zone>,
}

impl Firewall {
    /// `tailnet`: whether tailscale0 is in the zone FedoraServer.
    pub fn new(zones: &[(&str, Zone)], tailnet: bool) -> Firewall {
        let named = zones.iter().map(|(n, z)| (n.to_string(), z.clone()));
        let mut own = Firewall {
            zones: named.collect(),
            ..Firewall::default()
        };
        own.services.insert("ssh".into(), vec![]);
        if tailnet {
            own.interfaces
                .insert("tailscale0".into(), "FedoraServer".into());
        }
        own
    }
    /// What `mios-rdp firewall` leaves of it, and what it said.
    pub fn after(self, stage: &Stage) -> Res<(Firewall, String)> {
        let own = Arc::new(Mutex::new(self));
        let state = own.clone();
        stage.program("firewall-cmd", move |call, _| {
            lock(&state).answer(&call.args)
        });
        let done = stage.rdp(&["firewall"]).done()?;
        assert_eq!(done.code, 0, "{}", done.err);
        let left = lock(&own).clone();
        Ok((left, done.err))
    }
    pub fn zone(&self, name: &str) -> &Zone {
        &self.zones[name]
    }
    fn answer(&mut self, args: &[String]) -> Reply {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let args: Vec<&str> = args.into_iter().filter(|a| *a != "--permanent").collect();
        let value = |name: &str| {
            args.iter()
                .find_map(|a| a.strip_prefix(name)?.strip_prefix('='))
        };
        let list = |items: Vec<&String>, by: &str| {
            let items: Vec<&str> = items.into_iter().map(String::as_str).collect();
            (0, items.join(by) + "\n")
        };
        let done = (0, String::new());
        match args[..] {
            ["--state"] | ["--reload"] => return done,
            ["--get-services"] => return list(self.services.keys().collect(), " "),
            ["--get-zones"] => return list(self.zones.keys().collect(), " "),
            ["--get-default-zone"] => return (0, "public\n".into()),
            _ => {}
        }
        if let Some(name) = value("--get-zone-of-interface") {
            return match self.interfaces.get(name) {
                Some(zone) => (0, format!("{zone}\n")),
                None => (2, "no zone\n".into()),
            };
        }
        if let Some(name) = value("--new-service") {
            self.services.entry(name.into()).or_default();
            return done;
        }
        if let Some(name) = value("--service") {
            let ports = self.services.get_mut(name).unwrap();
            if args.contains(&"--get-ports") {
                return list(ports.iter().collect(), " ");
            }
            ports.extend(value("--add-port").map(String::from));
            ports.retain(|p| Some(p.as_str()) != value("--remove-port"));
            return done;
        }
        let Some(zone) = value("--zone").and_then(|name| self.zones.get_mut(name)) else {
            return (2, String::new());
        };
        if let Some(port) = value("--query-port") {
            return (
                (!zone.ports.iter().any(|p| p == port)).into(),
                String::new(),
            );
        }
        for (ask, part, by, items) in [
            ("--list-rich-rules", "rich-rule", "\n", &mut zone.rich),
            ("--list-ports", "port", " ", &mut zone.ports),
            ("--list-services", "service", " ", &mut zone.services),
        ] {
            if args.contains(&ask) {
                return list(items.iter().collect(), by);
            }
            if let Some(item) = value(&format!("--remove-{part}")) {
                let before = items.len();
                items.retain(|i| i != item);
                return ((items.len() == before).into(), String::new());
            }
            // The tests expect no plain port, so an attempt to add one is refused.
            if let Some(item) = value(&format!("--add-{part}")).filter(|_| part != "port") {
                if !items.iter().any(|i| i == item) {
                    items.push(item.into());
                }
                return done;
            }
        }
        (2, String::new())
    }
}
