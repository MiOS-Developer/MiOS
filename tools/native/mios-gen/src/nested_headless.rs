// AI-hint: The MiOS desktop without a screen that a remote connection gets (`mios-gen nested-session --target headless`,
// [desktop.nested.targets.headless]): its parent (wl_screenless.rs), its own D-Bus session bus and sound output, the
// desktop programs the live session gets from the user manager, and who is looking at it. A remote server holds a
// connection to <runtime>/clients.sock while a client watches; without one the display is off and the
// desktop ends after end_unused_min.
// AI-related: tools/native/mios-gen/src/nested_session.rs, tools/native/mios-gen/src/wl_screenless.rs,
//   tools/native/mios-gen/src/remote_desktop.rs, usr/share/mios/mios.toml [desktop.nested.targets.headless], usr/share/doc/mios/remote-desktop.md
// AI-functions: Desk, Session, Clients
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use toml::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct Desk {
    pub output: String,
    pub shell_entry: String,
    pub min_available_mb: u64,
    pub end_unused: Option<Duration>,
    pub end_empty: Option<Duration>,
    /// argv of every desktop program beside the shell.
    pub services: Vec<Vec<String>>,
    pub env: Vec<(String, String)>,
}

const CTX: &str = "desktop.nested.targets.headless";
/// WirePlumber profile without hardware (usr/share/wireplumber/wireplumber.conf.d/50-mios-desktop-session.conf).
#[cfg_attr(not(unix), allow(dead_code))]
const SOUND_PROFILE: &str = "mios-desktop-session";

impl Desk {
    pub fn from_ssot(data: &Value) -> Result<Self, String> {
        let t = crate::nested_session::headless_table(&data["desktop"]["nested"])?;
        let int = |k: &str, lo: i64, hi: i64| {
            t.get(k)
                .and_then(Value::as_integer)
                .filter(|v| (lo..=hi).contains(v))
                .ok_or(format!("{CTX}.{k} must be {lo}..{hi}"))
        };
        let text = |k: &str| {
            t.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(str::to_owned)
                .ok_or(format!("{CTX}.{k} must be a nonempty string"))
        };
        let minutes = |k: &str| {
            int(k, 0, 525_600).map(|m| (m > 0).then(|| Duration::from_secs(m as u64 * 60)))
        };
        let shell_entry = text("shell_entry")?;
        if !Path::new(&shell_entry).is_absolute() {
            return Err(format!("{CTX}.shell_entry must be an absolute path"));
        }
        let units = t
            .get("services")
            .and_then(Value::as_array)
            .ok_or(format!("{CTX}.services must be an array of user units"))?;
        let services = units
            .iter()
            .map(|u| {
                let u = u
                    .as_str()
                    .ok_or(format!("{CTX}.services entries must be strings"))?;
                // The unit's own command line: one copy of it, whoever starts the program.
                let exec = data["user_units"][u]["Service"]["ExecStart"]
                    .as_str()
                    .ok_or(format!(
                        "{CTX}.services: user_units.{u:?} has no plain ExecStart"
                    ))?;
                Ok(exec.split_whitespace().map(str::to_owned).collect())
            })
            .collect::<Result<Vec<Vec<String>>, String>>()?;
        let env = match t.get("env") {
            None => Vec::new(),
            Some(Value::Table(m)) => m
                .iter()
                .map(|(k, v)| {
                    v.as_str()
                        .map(|v| (k.clone(), v.to_owned()))
                        .ok_or(format!("{CTX}.env.{k} must be a string"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(format!("{CTX}.env must be a table")),
        };
        Ok(Self {
            output: text("output")?,
            shell_entry,
            min_available_mb: int("min_available_mb", 0, 1 << 20)? as u64,
            end_unused: minutes("end_unused_min")?,
            end_empty: minutes("end_empty_min")?,
            services,
            env,
        })
    }

    /// What every process of this desktop inherits. Its runtime directory is its own, so nothing it starts finds the live
    /// session's compositor, shell, bus, speakers or microphone.
    pub fn env(&self, own: &Path, seat: &str) -> Vec<(String, String)> {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut e: Vec<(String, String)> = [
            (
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", own.join("bus").display()),
            ),
            ("PIPEWIRE_RUNTIME_DIR", own.display().to_string()),
            (
                "PULSE_SERVER",
                format!("unix:{}", own.join("pulse/native").display()),
            ),
            ("XDG_CURRENT_DESKTOP", "Hyprland".into()),
            ("XDG_SESSION_DESKTOP", "Hyprland".into()),
            ("XDG_SESSION_TYPE", "wayland".into()),
            // The compositor would otherwise hand its display to the user manager of the live session.
            ("HYPRLAND_NO_SD_VARS", "1".into()),
            ("HYPRLAND_NO_SD_NOTIFY", "1".into()),
            ("HYPRLAND_NO_SD_TARGET", "1".into()),
            // No seat backend has this name. Hyprland asks for a seat even with a parent, and one without a compositor (a
            // text console, a person just signing in) would give it the machine's keyboard, mouse and screen.
            ("LIBSEAT_BACKEND", "none".into()),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .to_vec();
        e.extend(self.env.iter().map(|(k, v)| {
            (
                k.clone(),
                v.replace("{seat}", seat).replace("{home}", &home),
            )
        }));
        e
    }
}

/// The desktop's runtime directory under the person's own. A socket path holds 107 bytes and Hyprland's is
/// <runtime>/hypr/<62 bytes>/.socket2.sock, so the name has nine at most.
pub fn runtime(host: &Path, seat: &str) -> PathBuf {
    if seat.len() <= 6 {
        return host.join(format!("md-{seat}"));
    }
    let sum = seat.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    host.join(format!("md-{:06x}", sum & 0xff_ffff))
}

/// Mount points below `dir` (/proc/self/mountinfo): the document portal and GVfs mount the person's own files there.
pub fn mounts_below(mountinfo: &str, dir: &Path) -> Vec<PathBuf> {
    mountinfo
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(PathBuf::from)
        .filter(|m| m.starts_with(dir))
        .collect()
}

/// Remove what a desktop left behind. A mount in it shows real files: it is unmounted first, and while one is left
/// nothing is removed. One that appears meanwhile is another file system, which `rm` does not enter.
pub fn clear(dir: &Path) -> Result<(), String> {
    let mounts = || {
        mounts_below(
            &std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default(),
            dir,
        )
    };
    for m in mounts().iter().rev() {
        let _ = Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(m)
            .status();
    }
    if let Some(m) = mounts().first() {
        return Err(format!("{} is still mounted", m.display()));
    }
    let o = Command::new("rm")
        .args(["-rf", "--one-file-system", "--"])
        .arg(dir)
        .output()
        .map_err(|e| format!("rm: {e}"))?;
    if o.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_owned())
    }
}

/// X11 display numbers an X server listens on without a lock of a living process (a clean-up of /tmp removed it). The
/// next compositor takes such a number and the sockets of the running server with it.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn unlocked_x_displays(net_unix: &str, locked: impl Fn(u32) -> bool) -> Vec<u32> {
    let mut found: Vec<u32> = net_unix
        .lines()
        .filter_map(|l| {
            l.rsplit(' ')
                .next()?
                .trim_start_matches('@')
                .strip_prefix("/tmp/.X11-unix/X")
        })
        .filter_map(|n| n.trim_end_matches('_').parse().ok())
        .filter(|n| !locked(*n))
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The session's own D-Bus. It starts programs itself (no systemd activation), so they inherit this desktop.
#[cfg_attr(not(unix), allow(dead_code))]
pub fn bus(own: &Path) -> Command {
    let mut c = Command::new("dbus-daemon");
    c.args(["--session", "--nofork", "--nopidfile"])
        .arg(format!("--address=unix:path={}", own.join("bus").display()));
    c
}

#[cfg_attr(unix, allow(dead_code))]
fn non_unix_headless_error(own: &Path) -> String {
    format!(
        "a headless desktop at {} needs a Unix host (Wayland and D-Bus use Unix sockets)",
        own.display()
    )
}

#[cfg(not(unix))]
pub use non_unix::*;
#[cfg(not(unix))]
mod non_unix {
    use super::*;
    use crate::gpu_topology::{Gpu, RenderChoice};

    /// A desktop without a screen runs Wayland, D-Bus and PipeWire over Unix sockets, so off Unix it cannot start.
    pub enum Running {}

    impl Running {
        pub fn start(
            own: &Path,
            _render: &RenderChoice,
            _gpus: &[Gpu],
            _size: (u32, u32),
        ) -> Result<Self, String> {
            Err(non_unix_headless_error(own))
        }

        pub fn programs(
            &self,
            _desk: &Desk,
            _own: &Path,
            _env: &dyn Fn(&mut Command),
        ) -> Result<(), String> {
            match *self {}
        }

        pub fn watch(
            &self,
            _desk: &Desk,
            _show: impl Fn(bool),
            _busy: impl Fn() -> bool,
        ) -> Option<String> {
            match *self {}
        }

        pub fn stop(&self) {
            match *self {}
        }
    }
}

#[cfg(unix)]
pub use unix::*;
#[cfg(unix)]
mod unix {
    use super::*;
    use crate::gpu_topology::{Gpu, RenderChoice};
    use crate::wl_screenless::{serve, Screenless};
    use std::{
        io::{Read, Write},
        os::unix::{
            fs::MetadataExt,
            net::{UnixListener, UnixStream},
        },
        process::{Child, Stdio},
        sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc, Mutex,
        },
        thread,
        time::Instant,
    };

    /// The node the desktop renders on: the chosen GPU's, else the first GPU with a render node, else any DRM card (software
    /// rendering needs one for its buffers).
    pub fn render_node(
        choice: &RenderChoice,
        gpus: &[Gpu],
        dri: &Path,
    ) -> Result<std::fs::File, String> {
        let chosen = choice.gpu.as_ref().and_then(|g| g.render.clone());
        let mut nodes: Vec<PathBuf> = chosen
            .into_iter()
            .chain(gpus.iter().filter_map(|g| g.render.clone()))
            .collect();
        for prefix in ["renderD", "card"] {
            let mut found: Vec<PathBuf> = std::fs::read_dir(dri)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
                })
                .collect();
            found.sort();
            nodes.extend(found);
        }
        nodes
            .into_iter()
            .find_map(|p| std::fs::File::options().read(true).write(true).open(p).ok())
            .ok_or_else(|| format!("no graphics device in {} can be opened: a desktop without a screen needs one to draw on", dri.display()))
    }

    /// What runs beside the compositor and the shell of a desktop without a screen.
    pub struct Running {
        clients: Arc<Clients>,
        programs: Mutex<Vec<Child>>,
        checked: Mutex<Instant>,
        x_locks: Vec<PathBuf>,
        /// Held while the compositor opens it too. The first one to open a card without a render node controls its screens:
        /// were that the compositor, nobody could sign in at the screen afterwards.
        device: Mutex<Option<std::fs::File>>,
    }
    impl Running {
        /// Before the compositor: its parent, and the socket remote clients hold.
        pub fn start(
            own: &Path,
            render: &RenderChoice,
            gpus: &[Gpu],
            size: (u32, u32),
        ) -> Result<Self, String> {
            let device = render_node(render, gpus, Path::new("/dev/dri"))?;
            let rdev = device.metadata().map_err(|e| e.to_string())?.rdev();
            let sock = own.join("parent-wayland");
            let listener =
                UnixListener::bind(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
            serve(listener, Arc::new(Screenless { rdev, size }));
            Ok(Self {
                clients: Clients::listen(&own.join("clients.sock"))?,
                programs: Mutex::new(Vec::new()),
                checked: Mutex::new(Instant::now()),
                x_locks: lock_x_displays(),
                device: Mutex::new(Some(device)),
            })
        }
        fn run(
            &self,
            own: &Path,
            name: &str,
            mut c: Command,
            env: &dyn Fn(&mut Command),
        ) -> Result<(), String> {
            let log = std::fs::File::create(own.join(format!("{name}.log")))
                .map_err(|e| e.to_string())?;
            env(&mut c);
            let child = c
                .stdin(Stdio::null())
                .stdout(log.try_clone().map_err(|e| e.to_string())?)
                .stderr(log)
                .spawn()
                .map_err(|e| format!("{name}: {e}"))?;
            self.programs.lock().unwrap().push(child);
            Ok(())
        }
        /// After the compositor: the session's bus, sound and desktop programs.
        pub fn programs(
            &self,
            desk: &Desk,
            own: &Path,
            env: &dyn Fn(&mut Command),
        ) -> Result<(), String> {
            self.device.lock().unwrap().take();
            self.run(own, "bus", bus(own), env)?;
            for (name, args, ready) in [
                ("pipewire", &[][..], "pipewire-0"),
                ("wireplumber", &["-p", SOUND_PROFILE][..], ""),
                ("pipewire-pulse", &[][..], "pulse/native"),
            ] {
                let mut c = Command::new(name);
                c.args(args);
                self.run(own, name, c, env)?;
                wait_for(own, ready);
            }
            wait_for(own, "bus");
            for argv in &desk.services {
                // The real input devices belong to the live session: nothing here reads their buttons.
                let mut c = Command::new("bwrap");
                c.args([
                    "--die-with-parent",
                    "--bind",
                    "/",
                    "/",
                    "--dev-bind",
                    "/dev",
                    "/dev",
                ]);
                if Path::new("/dev/input").exists() {
                    c.args(["--tmpfs", "/dev/input"]);
                }
                c.arg("--").args(argv);
                let name = argv
                    .join("-")
                    .rsplit('/')
                    .next()
                    .unwrap_or("program")
                    .to_owned();
                if let Err(e) = self.run(own, &name, c, env) {
                    eprintln!("[mios-desktop] {e}");
                }
            }
            Ok(())
        }
        /// Once a round of the launcher: the display is on while somebody looks (`show` switches it); Some(reason) when the
        /// desktop has been unused long enough to end. `busy` tells whether a window is open.
        pub fn watch(
            &self,
            desk: &Desk,
            show: impl Fn(bool),
            busy: impl Fn() -> bool,
        ) -> Option<String> {
            let want = self.clients.unused() < Duration::from_secs(10);
            if self.clients.shown.load(Ordering::SeqCst) != want {
                show(want);
                self.clients.shown.store(want, Ordering::SeqCst);
            }
            let mut checked = self.checked.lock().unwrap();
            if checked.elapsed() < Duration::from_secs(10) {
                return None;
            }
            *checked = Instant::now();
            let unused = self.clients.unused();
            let over = |limit: Option<Duration>| limit.is_some_and(|l| unused >= l);
            if over(desk.end_unused) || (over(desk.end_empty) && !busy()) {
                return Some(format!(
                    "nobody has used this desktop for {} minutes; it ends",
                    unused.as_secs() / 60
                ));
            }
            None
        }
        pub fn stop(&self) {
            for mut c in self.programs.lock().unwrap().drain(..).rev() {
                let _ = c.kill();
                let _ = c.wait();
            }
            for l in &self.x_locks {
                let _ = std::fs::remove_file(l);
            }
        }
    }
    fn lock_x_displays() -> Vec<PathBuf> {
        let lock = |n: u32| PathBuf::from(format!("/tmp/.X{n}-lock"));
        unlocked_x_displays(
            &std::fs::read_to_string("/proc/net/unix").unwrap_or_default(),
            |n| {
                std::fs::read_to_string(lock(n))
                    .ok()
                    .and_then(|t| t.trim().parse::<u32>().ok())
                    .is_some_and(|pid| Path::new("/proc").join(pid.to_string()).exists())
            },
        )
        .into_iter()
        .map(lock)
        .filter(|p| {
            // Compositors write it read-only.
            let _ = std::fs::remove_file(p);
            std::fs::File::create_new(p)
                .is_ok_and(|mut f| writeln!(f, "{:010}", std::process::id()).is_ok())
        })
        .collect()
    }

    /// A running desktop, as a remote server reaches it. Holding this counts as a client that watches.
    pub struct Session {
        pub runtime: PathBuf,
        pub instance: String,
        pub display: PathBuf,
        pub output: String,
        _watching: UnixStream,
    }
    impl Session {
        pub fn read(dir: &Path) -> Option<Self> {
            let mut watching = UnixStream::connect(dir.join("clients.sock")).ok()?;
            watching
                .set_read_timeout(Some(Duration::from_secs(5)))
                .ok()?;
            watching.read_exact(&mut [0]).ok()?;
            let d: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join("session.json")).ok()?)
                    .ok()?;
            let s = |k: &str| d["serve"][k].as_str().map(str::to_owned);
            Some(Self {
                runtime: dir.to_owned(),
                instance: s("hypr_instance")?,
                display: dir.join(s("wayland_display")?),
                output: s("output")?,
                _watching: watching,
            })
        }
        /// The person's desktop for remote connections: the running one, or a new one.
        pub fn open(data: &Value, host: &Path) -> Result<Self, String> {
            let t = crate::nested_session::headless_table(&data["desktop"]["nested"])?;
            let seat = t
                .get("seat")
                .and_then(Value::as_str)
                .ok_or(format!("{CTX}.seat missing"))?;
            let dir = runtime(host, seat);
            if let Some(s) = Self::read(&dir) {
                return Ok(s);
            }
            let unit = format!("mios-desktop-session@{seat}.service");
            let o = Command::new("systemctl")
                .args(["--user", "start", &unit])
                .output()
                .map_err(|e| format!("systemctl: {e}"))?;
            if !o.status.success() {
                return Err(format!(
                    "{unit}: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                ));
            }
            let end = Instant::now() + Duration::from_secs(80);
            while Instant::now() < end {
                if let Some(s) = Self::read(&dir) {
                    return Ok(s);
                }
                // It refuses at once, for example without enough free memory.
                let state = Command::new("systemctl")
                    .args(["--user", "is-active", &unit])
                    .output();
                if state
                    .is_ok_and(|o| [&b"failed"[..], b"inactive"].contains(&o.stdout.trim_ascii()))
                {
                    break;
                }
                thread::sleep(Duration::from_millis(300));
            }
            Err(format!(
                "{unit} started no desktop; see journalctl --user -u {unit}"
            ))
        }
    }

    fn wait_for(own: &Path, name: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        while !name.is_empty() && !own.join(name).exists() && Instant::now() < end {
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// The remote clients: one open connection each. It answers with one byte once the display is on.
    pub struct Clients {
        count: AtomicUsize,
        shown: AtomicBool,
        changed: Mutex<Instant>,
    }
    impl Clients {
        pub fn listen(path: &Path) -> Result<Arc<Self>, String> {
            let l = UnixListener::bind(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let me = Arc::new(Self {
                count: AtomicUsize::new(0),
                shown: AtomicBool::new(true),
                changed: Mutex::new(Instant::now()),
            });
            let c = me.clone();
            thread::spawn(move || {
                for mut s in l.incoming().flatten() {
                    let c = c.clone();
                    c.step(1);
                    thread::spawn(move || {
                        while !c.shown.load(Ordering::SeqCst) {
                            thread::sleep(Duration::from_millis(10));
                        }
                        let _ = s.write_all(b"\n");
                        let mut b = [0u8; 256];
                        while s.read(&mut b).is_ok_and(|n| n > 0) {}
                        c.step(-1);
                    });
                }
            });
            Ok(me)
        }
        fn step(&self, by: isize) {
            let mut t = self.changed.lock().unwrap();
            if by > 0 {
                self.count.fetch_add(1, Ordering::SeqCst);
            } else {
                self.count.fetch_sub(1, Ordering::SeqCst);
            }
            *t = Instant::now();
        }
        fn count(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
        /// How long nobody has been looking.
        pub fn unused(&self) -> Duration {
            let t = self.changed.lock().unwrap();
            if self.count() > 0 {
                Duration::ZERO
            } else {
                t.elapsed()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vendor() -> Value {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        mios_resolver::resolve_vendor_projection(&root).unwrap()
    }

    /// Hyprland's event socket must fit a socket path in the longest usual runtime directory.
    #[test]
    fn the_runtime_directory_leaves_room_for_the_compositors_sockets() {
        let host = Path::new("/run/user/1000");
        for seat in ["remote", "r", "a-seat-label-with-32-characters-"] {
            let p = runtime(host, seat)
                .join("hypr")
                .join("0".repeat(62))
                .join(".socket2.sock");
            assert!(p.as_os_str().len() <= 107, "{}", p.display());
        }
        assert_ne!(runtime(host, "long-label-1"), runtime(host, "long-label-2"));
    }

    /// The document portal shows the person's own files below the runtime directory: they are found before it is removed.
    #[test]
    fn mounts_below_a_desktop_are_found_and_the_neighbours_are_not() {
        let info = "742 48 0:378 / /run/user/1000/md-remote/doc rw - fuse.portal portal rw\n\
                    743 48 0:379 / /run/user/1000/md-remote2/doc rw - fuse.portal portal rw\n\
                    744 48 0:380 / /run/user/1000/doc rw - fuse.portal portal rw\n";
        assert_eq!(
            mounts_below(info, Path::new("/run/user/1000/md-remote")),
            [PathBuf::from("/run/user/1000/md-remote/doc")]
        );
    }

    /// A running X server whose lock file a clean-up removed keeps its display number.
    #[test]
    fn an_x_server_without_a_lock_file_keeps_its_display() {
        let unix = "Num RefCount Protocol Flags Type St Inode Path\n\
                    0: 00000002 00000000 00010000 0001 01 1 /tmp/.X11-unix/X0\n\
                    0: 00000002 00000000 00010000 0001 01 2 /tmp/.X11-unix/X0_\n\
                    0: 00000002 00000000 00010000 0001 01 3 @/tmp/.X11-unix/X1\n\
                    0: 00000002 00000000 00010000 0001 01 4 /run/user/1000/wayland-1\n";
        assert_eq!(unlocked_x_displays(unix, |_| false), [0, 1]);
        assert_eq!(unlocked_x_displays(unix, |n| n == 0), [1]);
    }

    /// Every program of the desktop gets its own bus, sound and display; the user manager of the live session gets none of
    /// them, and the compositor's configuration starts nothing through it.
    #[test]
    fn a_desktop_without_a_screen_keeps_to_itself() {
        let data = vendor();
        let desk = Desk::from_ssot(&data).unwrap();
        let own = Path::new("/run/user/1000/md-remote");
        let env: std::collections::HashMap<_, _> = desk.env(own, "remote").into_iter().collect();
        for k in [
            "DBUS_SESSION_BUS_ADDRESS",
            "PULSE_SERVER",
            "PIPEWIRE_RUNTIME_DIR",
        ] {
            assert!(
                env[k].contains("/run/user/1000/md-remote"),
                "{k}={}",
                env[k]
            );
        }
        assert_eq!(env["HYPRLAND_NO_SD_VARS"], "1");
        assert!(
            !["", "seatd", "logind", "builtin", "noop"].contains(&env["LIBSEAT_BACKEND"].as_str())
        );
        assert!(env["MIOS_PORTAL_PROFILE"].ends_with("-remote"), "{env:?}");
        assert!(!desk.services.is_empty());
        let lua = crate::nested_session::project_headless(&data).unwrap();
        for word in [
            "systemctl",
            "dbus-update-activation-environment",
            "HDMI-A-1",
        ] {
            assert!(!lua.contains(word), "{word} in the configuration");
        }
        assert!(lua.contains("output=\"HEADLESS-MIOS\""));
        // client_scale draws its programs at the size the remote screen needs; the live desktop's remote outputs stay
        assert!(lua.contains("apply_local = false, apply_remote = true"));
        let mut plain = data.clone();
        plain["desktop"]["nested"]["targets"]["headless"]["client_scale"] =
            toml::Value::Boolean(false);
        let off = crate::nested_session::project_headless(&plain).unwrap();
        assert!(off.contains("apply_local = false, apply_remote = false"));
        let live = crate::render::render_hyprland::project(&data).unwrap();
        assert!(live.contains("apply_local = true, apply_remote = false"));
    }

    /// One byte once the display is on; a closed connection is a client that left.
    #[cfg(unix)]
    #[test]
    fn a_client_is_counted_while_it_is_connected() {
        use std::io::Read;
        let d = tempfile::tempdir().unwrap();
        let c = Clients::listen(&d.path().join("clients.sock")).unwrap();
        assert!(c.unused() > Duration::ZERO);
        let mut s = std::os::unix::net::UnixStream::connect(d.path().join("clients.sock")).unwrap();
        s.read_exact(&mut [0]).unwrap();
        assert_eq!(c.unused(), Duration::ZERO);
        drop(s);
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while c.unused() == Duration::ZERO && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(c.unused() > Duration::ZERO);
    }

    #[test]
    fn non_unix_headless_error_names_path_and_unix_sockets() {
        let msg = non_unix_headless_error(Path::new("/tmp/md-remote"));
        assert!(msg.contains("md-remote"), "{msg}");
        assert!(msg.contains("Unix"), "{msg}");
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_running_start_refuses() {
        let render = crate::gpu_topology::RenderChoice {
            gpu: None,
            reason: String::new(),
        };
        let err = Running::start(Path::new("C:\\md-remote"), &render, &[], (1920, 1080))
            .err()
            .expect("non-unix Running::start must fail");
        assert!(err.contains("Unix"), "{err}");
    }
}
