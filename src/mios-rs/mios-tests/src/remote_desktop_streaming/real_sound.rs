// AI-hint: Opt-in checks of the native RDP server's speaker and microphone with a FreeRDP client: the sound that arrives, nothing when it is not allowed, and both back after the sound server restarts. All sound stays in two private PipeWire servers without hardware.
// AI-related: src/mios-rdp-server/crates/mios-rdp-server/src/remote_audio.rs, src/mios-rdp-server/crates/mios-rdp-server/src/redirect.rs, usr/share/doc/mios/remote-audio.md, src/mios-rs/mios-tests/src/remote_desktop_streaming/real_desktop.rs
use super::{
    real_desktop::{ends, unchanged, var, wait, Session},
    stage::*,
};
use crate::support::*;
use serde_json::json;
use std::{
    collections::BTreeMap,
    f64::consts::TAU,
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    thread,
    time::Duration,
};

const RATE: usize = 48_000;
const DEFAULTS: [&str; 2] = ["lab-default-speaker", "lab-default-mic"];
const QUIET: &str = "context.properties = { module.rt = false module.portal = false module.x11.bell = false module.jackdbus-detect = false }\n";
const POLICY: &str = "wireplumber.profiles = { mios-private = { inherits = [ policy, mixin.systemwide-session, mixin.stateless ]
  support.dbus = disabled  support.system-dbus = disabled  hardware.audio = disabled
  hardware.bluetooth = disabled  hardware.video-capture = disabled } }\n";

/// A 440 Hz tone of 16-bit samples, from a moment on.
fn tone(from: usize, frames: usize, channels: usize) -> Vec<u8> {
    let at = |i: usize| (12_000.0 * (TAU * 440.0 * i as f64 / RATE as f64).sin()) as i16;
    (from..from + frames)
        .flat_map(|i| at(i).to_le_bytes().repeat(channels))
        .collect()
}
/// The loudness (RMS) of 16-bit samples, and how many there are.
fn loudness(sound: &[u8]) -> (f64, usize) {
    let samples = sound
        .as_chunks()
        .0
        .iter()
        .map(|two| f64::from(i16::from_le_bytes(*two)));
    let (power, count) = samples.fold((0.0, 0), |(power, n), v| (power + v * v, n + 1));
    ((power / f64::from(count.max(1))).sqrt(), count as usize)
}

/// A private PipeWire with no hardware, no session bus and a policy that keeps nothing.
struct Lab {
    dir: tempfile::TempDir,
    programs: Mutex<BTreeMap<&'static str, Child>>,
}
impl Lab {
    fn new() -> Lab {
        let lab = Lab {
            dir: tempfile::tempdir().unwrap(),
            programs: Mutex::default(),
        };
        for (file, text) in [
            ("pipewire/pipewire.conf.d", QUIET),
            ("pipewire/pipewire-pulse.conf.d", QUIET),
            ("wireplumber/wireplumber.conf.d", POLICY),
        ] {
            write(
                &lab.at("home/.config").join(file).join("10-private.conf"),
                text,
            );
        }
        fs::create_dir(lab.at("run")).unwrap();
        fs::set_permissions(lab.at("run"), fs::Permissions::from_mode(0o700)).unwrap();
        lab
    }
    fn start() -> Lab {
        let lab = Lab::new();
        lab.launch("pipewire", &[]);
        until("PipeWire is up", || lab.at("run/pipewire-0").exists()).unwrap();
        lab.launch("wireplumber", &["-p", "mios-private"]);
        lab.start_pulse();
        lab
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn server(&self) -> String {
        format!("unix:{}", self.at("run/pulse/native").display())
    }
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("PULSE_SERVER", self.server());
        for (name, path) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "home/.config"),
            ("XDG_STATE_HOME", "home/.local/state"),
            ("XDG_DATA_HOME", "home/.local/share"),
            ("XDG_RUNTIME_DIR", "run"),
            ("PIPEWIRE_RUNTIME_DIR", "run"),
        ] {
            command.env(name, self.at(path));
        }
        command.env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", self.at("no-bus").display()),
        );
        command
    }
    fn launch(&self, program: &'static str, args: &[&str]) {
        let log = fs::File::create(self.at(&format!("{program}.log"))).unwrap();
        let mut command = self.command(program);
        command
            .args(args)
            .stderr(log.try_clone().unwrap())
            .stdout(log);
        lock(&self.programs).insert(program, command.spawn().unwrap());
    }
    fn stop(&self, program: &str) {
        if let Some(mut child) = lock(&self.programs).remove(program) {
            ends(&mut child, 0.0, "-TERM");
        }
    }
    /// The sound server, with the devices of a person's own machine as its defaults.
    fn start_pulse(&self) {
        let _ = fs::remove_file(self.at("run/pulse/native"));
        self.launch("pipewire-pulse", &[]);
        until("the sound server answers", || {
            self.command("pactl")
                .arg("info")
                .output()
                .unwrap()
                .status
                .success()
        })
        .unwrap();
        let _ = fs::remove_file(self.at("default-mic"));
        let own = |name: &str| format!("device.description={name} priority.session=1500");
        let speaker = format!("sink_properties=\"{}\"", own("Lab-Speaker"));
        self.pactl(&[
            "load-module",
            "module-null-sink",
            &format!("sink_name={}", DEFAULTS[0]),
            &speaker,
        ]);
        self.pipe_source(
            DEFAULTS[1],
            "default-mic",
            &format!("source_properties=\"{}\"", own("Lab-Microphone")),
        );
        self.set_defaults();
    }
    fn restart_pulse(&self) {
        self.stop("pipewire-pulse");
        wait(0.3);
        self.start_pulse();
    }
    fn set_defaults(&self) {
        let set = |which: &str, name: &str| {
            self.command("pactl")
                .args([which, name])
                .stderr(Stdio::null())
                .status()
                .unwrap();
        };
        until("the lab's defaults", || {
            set("set-default-sink", DEFAULTS[0]); // Refused until the policy has started.
            set("set-default-source", DEFAULTS[1]);
            self.defaults() == DEFAULTS
        })
        .unwrap();
    }
    fn pactl(&self, args: &[&str]) -> String {
        let done = self.command("pactl").args(args).output().unwrap();
        assert!(
            done.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&done.stderr)
        );
        String::from_utf8(done.stdout).unwrap().trim().into()
    }
    fn defaults(&self) -> [String; 2] {
        ["get-default-sink", "get-default-source"].map(|which| self.pactl(&[which]))
    }
    /// Whether it has a sink or a source whose name has `name` in it.
    fn has(&self, kind: &str, name: &str) -> bool {
        self.pactl(&["list", "short", kind]).contains(name)
    }
    /// A source that plays what is written to a file here.
    fn pipe_source(&self, name: &str, file: &str, more: &str) {
        let (name, file) = (
            format!("source_name={name}"),
            format!("file={}", self.at(file).display()),
        );
        let mut args = vec![
            "load-module",
            "module-pipe-source",
            &name,
            &file,
            "format=s16le",
            "rate=48000",
            "channels=1",
        ];
        args.extend((!more.is_empty()).then_some(more));
        self.pactl(&args);
    }
    fn stream(&self, program: &str, device: &str, channels: usize) -> Command {
        let mut command = self.command(program);
        command.args([
            &format!("--device={device}"),
            "--raw",
            "--format=s16le",
            "--rate=48000",
        ]);
        command
            .args([&format!("--channels={channels}"), "--latency-msec=20"])
            .stderr(Stdio::null());
        command
    }
    /// What a device gives for so long, while `meanwhile` runs.
    fn record(
        &self,
        device: &str,
        channels: usize,
        seconds: f64,
        meanwhile: impl FnOnce(),
    ) -> Vec<u8> {
        let mut recorder = self
            .stream("parec", device, channels)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = recorder.stdout.take().unwrap();
        let sound = thread::spawn(move || {
            let mut sound = vec![];
            let _ = out.read_to_end(&mut sound);
            sound
        });
        meanwhile();
        wait(seconds);
        ends(&mut recorder, 0.0, "-TERM");
        sound.join().unwrap()
    }
    fn play(&self, device: &str, sound: &[u8]) {
        let mut player = self
            .stream("pacat", device, 2)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        player.stdin.take().unwrap().write_all(sound).unwrap();
        ends(&mut player, 10.0, "-TERM");
    }
    /// Without configured defaults it picks devices by their priority.
    fn forget_defaults(&self) {
        for key in [
            "default.configured.audio.sink",
            "default.configured.audio.source",
        ] {
            self.command("pw-metadata")
                .args(["-n", "default", "0", key, "-d"])
                .output()
                .unwrap();
        }
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        for program in ["pipewire-pulse", "wireplumber", "pipewire"] {
            self.stop(program);
        }
    }
}

/// Speaks into a pipe source until told to stop.
fn speak(into: &PathBuf, stop: &AtomicBool) {
    let flags = libc::O_NONBLOCK | libc::O_NOFOLLOW;
    let mut pipe = fs::File::options()
        .write(true)
        .custom_flags(flags)
        .open(into)
        .unwrap();
    for at in (0..).step_by(480) {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let _ = pipe.write(&tone(at, 480, 1)); // Nobody listens yet when it is full.
        thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Clone, Copy, Default)]
struct Sound {
    speaker: bool,
    microphone: bool,
    /// The sound server restarts while the client is there; whether RDP's own devices come back.
    restart: Option<bool>,
    no_defaults: bool,
}
const CLIENT_SPEAKER: &str = "mios-rdp-client-speaker";
const CLIENT_MICROPHONE: &str = "mios-rdp-client-mic";

/// A connection to a server with these permissions; `here` is its sound server, `there` the client's.
fn connection(name: &str, own: Sound, here: &Lab, there: &Lab) -> Check {
    let [speaker, microphone] =
        ["speaker", "mic"].map(|kind| format!("mios-rdp-test-{kind}-{}", name.replace(' ', "-")));
    let mut session = Session::new(json!({
        "mode": "mirror", "hypr_instance": var("HYPRLAND_INSTANCE_SIGNATURE"), "target_hz": 30, "min_hz": 15,
        "redirect": {"audio_output": own.speaker, "microphone": own.microphone, "camera": false, "drives": false},
        "native": {
            "audio_server": here.server(), "audio_recovery_interval_ms": 250,
            "audio_recovery_attempts": if own.restart == Some(false) { 0 } else { 60 },
        },
        "naming": {"speaker_sink_prefix": speaker, "microphone_source_prefix": microphone},
    }));
    if own.no_defaults {
        here.forget_defaults();
    }
    session.screen();
    // It asks for both, whatever the server allows.
    let client = session.client_with(&session.text("pw"), |client| {
        client.args([
            "/sec:tls",
            "/size:640x480",
            "-clipboard",
            "-grab-keyboard",
            "-grab-mouse",
        ]);
        client.arg(format!("/sound:sys:pulse,dev:{CLIENT_SPEAKER}"));
        client.arg(format!("/microphone:sys:pulse,dev:{CLIENT_MICROPHONE}"));
        client.env("PULSE_SERVER", there.server());
    });
    session.others.push(client);
    assert!(session.attached(), "{}", session.log());

    let stats = |kind: &str| session.stats()[kind].clone();
    let ready = |kind: &str| stats(kind)["native_ready"] == true;
    if !own.speaker || !own.microphone {
        wait(3.0);
    }
    for (allowed, kind, devices, prefix) in [
        (own.speaker, "speaker", "sinks", &speaker),
        (own.microphone, "microphone", "sources", &microphone),
    ] {
        if allowed {
            until(&format!("{kind} ready"), || ready(kind))
                .map_err(|why| format!("{why}: {}", session.log()))?;
        } else {
            assert!(
                !ready(kind) && !here.has(devices, prefix),
                "{kind} is there without permission"
            );
        }
    }
    let device = |kind: &str, key: &str| stats(kind)[key].as_str().unwrap_or_default().to_string();
    let (sink, source) = (device("speaker", "sink"), device("microphone", "source"));
    let heard = |when: &str| {
        let monitor = format!("{CLIENT_SPEAKER}.monitor");
        if own.speaker {
            assert!(
                sink.starts_with(&speaker) && here.has("sinks", &sink),
                "{sink}"
            );
            let (loud, count) = loudness(
                &there.record(&monitor, 2, 1.0, || here.play(&sink, &tone(0, 2 * RATE, 2))),
            );
            assert!(
                count >= RATE && loud > 1000.0,
                "speaker {when}: {loud} in {count} samples"
            );
        } else {
            let (loud, _) = loudness(&there.record(&monitor, 2, 2.0, || ()));
            assert!(loud < 50.0, "the client hears something: {loud}");
        }
        if own.microphone {
            let (loud, count) = loudness(&here.record(&source, 1, 2.0, || ()));
            assert!(
                count >= RATE / 5 && loud > 1000.0,
                "microphone {when}: {loud} in {count} samples"
            );
        }
    };
    heard("at first");
    if own.no_defaults {
        wait(1.5);
        assert_eq!(
            here.defaults(),
            DEFAULTS,
            "RDP's devices became the defaults"
        );
    }
    let back = |kind: &str, key: &str, devices: &str, name: &str| {
        let now = stats(kind);
        now["native_ready"] == true
            && now["recoveries"].as_u64() >= Some(1)
            && now[key] == name
            && here.has(devices, name)
    };
    match own.restart {
        Some(true) => {
            here.restart_pulse();
            if own.microphone {
                until("the microphone is back", || {
                    back("microphone", "source", "sources", &source)
                })?;
            }
            if own.speaker {
                until("the speaker is back", || {
                    back("speaker", "sink", "sinks", &sink)
                })?;
            }
            heard("after a restart");
        }
        Some(false) => {
            here.restart_pulse();
            wait(4.0);
            assert!(!here.has("sources", &source) && !here.has("sinks", &sink));
            assert!(!ready("microphone") && !ready("speaker"));
        }
        None => {}
    }
    if own.restart != Some(false) {
        let forwarded = |kind: &str| stats(kind)["bytes_forwarded"].as_u64().unwrap_or_default();
        assert!(
            !own.microphone || forwarded("microphone") >= 19_200,
            "{}",
            stats("microphone")
        );
        let waves = stats("speaker")["waves_sent"].as_u64();
        assert!(
            !own.speaker || (waves > Some(0) && forwarded("speaker") > 0),
            "{}",
            stats("speaker")
        );
    }
    // It ends cleanly while the client is there, and leaves nothing.
    let mut server = session.server.take().unwrap();
    ends(&mut server, 0.0, "-TERM");
    assert_eq!(server.wait()?.code(), Some(0), "{}", session.log());
    until("RDP's devices are gone", || {
        !here.has("sinks", &speaker) && !here.has("sources", &microphone)
    })?;
    let left = fs::read_dir(PathBuf::from(var("XDG_RUNTIME_DIR")).join("mios-rdp"))
        .into_iter()
        .flatten();
    assert!(!left
        .flatten()
        .any(|file| file.file_name().to_string_lossy().starts_with(&speaker)));
    if own.no_defaults {
        here.set_defaults();
    }
    Ok(())
}

#[test]
#[ignore = "needs FreeRDP, MIOS_RDP_BIN and the environment of a nested MiOS session: cargo test -p mios-tests -- --ignored real_sound"]
fn real_sound_goes_both_ways_over_rdp() {
    assert!(
        var("XDG_RUNTIME_DIR").contains("mios-nested-desktop-"),
        "run this inside a nested session"
    );
    let person = || {
        let ask = |args: &[&str]| {
            let server = format!("unix:/run/user/{}/pulse/native", uid());
            let told = Command::new("pactl")
                .args(args)
                .env("PULSE_SERVER", server)
                .output()
                .unwrap();
            String::from_utf8(told.stdout).unwrap()
        };
        assert!(!ask(&["list", "short", "sinks"]).contains("mios-rdp-test-"));
        [ask(&["get-default-sink"]), ask(&["get-default-source"])]
    };
    let before = person();
    let (here, there) = (Lab::start(), Lab::start());
    there.pactl(&[
        "load-module",
        "module-null-sink",
        &format!("sink_name={CLIENT_SPEAKER}"),
        "rate=48000",
        "channels=2",
    ]);
    there.pipe_source(CLIENT_MICROPHONE, "voice", "");
    let (stop, voice) = (AtomicBool::new(false), there.at("voice"));
    let both = Sound {
        speaker: true,
        microphone: true,
        ..Sound::default()
    };
    let cases = [
        (
            "speaker",
            Sound {
                microphone: false,
                ..both
            },
        ),
        ("neither allowed", Sound::default()),
        (
            "restart",
            Sound {
                restart: Some(true),
                ..both
            },
        ),
        (
            "microphone restart",
            Sound {
                speaker: false,
                restart: Some(true),
                ..both
            },
        ),
        (
            "restart without recovery",
            Sound {
                restart: Some(false),
                ..both
            },
        ),
        (
            "no configured defaults",
            Sound {
                no_defaults: true,
                ..both
            },
        ),
    ];
    thread::scope(|scope| {
        scope.spawn(|| speak(&voice, &stop));
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for (name, own) in cases {
                println!("{name}");
                unchanged(|| connection(name, own, &here, &there)).unwrap();
            }
        }));
        stop.store(true, Ordering::Relaxed);
        ran.unwrap_or_else(|why| std::panic::resume_unwind(why));
    });
    assert_eq!(
        (here.defaults(), there.defaults()),
        (DEFAULTS.map(String::from), DEFAULTS.map(String::from))
    );
    assert_eq!(person(), before, "the person's own sound changed");
}
