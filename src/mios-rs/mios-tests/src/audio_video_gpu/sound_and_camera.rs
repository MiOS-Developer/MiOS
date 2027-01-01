// AI-hint: Tests of sound, cameras and wake words.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/audio_video_gpu.rs, tests/fixtures/audio-sharing
use crate::support::*;
use std::{fs, path::Path};

pub const CASES: &[Case] = &[
    (
        "echo cancelling is offered but never replaces the microphone",
        echo_cancelling,
    ),
    (
        "programs share the DualSense microphone",
        dualsense_microphone,
    ),
    ("desktops install the sound packages", sound_packages),
    ("the global Flatpak rules leave sound alone", flatpak_sound),
    (
        "the image rebuilds a portal that reconnects",
        portal_rebuild,
    ),
    ("the portal always comes back", || {
        for file in ["10-mios.conf", "10-mios-restart.conf"] {
            let unit = text(&format!(
                "usr/lib/systemd/user/xdg-desktop-portal-hyprland.service.d/{file}"
            ));
            assert_eq!(unit_values(unit, "Service", "Restart"), ["always"]);
        }
        Ok(())
    }),
    ("the wake word service and its command", wake_word),
    ("old camera programs get the V4L2 library", camera_launcher),
];

/// A PipeWire or WirePlumber file without its comments.
fn sound_config(path: &str) -> String {
    let code = |line: &'static str| line.split('#').next().unwrap();
    text(path).lines().map(code).collect::<Vec<_>>().join("\n")
}

/// The text between the braces that follow `start`.
fn block<'a>(file: &'a str, start: &str) -> &'a str {
    let at = file.find(start).unwrap_or_else(|| panic!("no {start}"));
    let inside = &file[at + file[at..].find('{').unwrap() + 1..];
    let mut depth = 1;
    let end = inside.find(|c| {
        depth += i32::from(c == '{') - i32::from(c == '}');
        depth == 0
    });
    &inside[..end.unwrap()]
}

fn echo_cancelling() -> Check {
    let config = sound_config("etc/pipewire/pipewire.conf.d/20-aec-loopback.conf");
    has(
        &config,
        &[
            "libpipewire-module-echo-cancel",
            "aec/libspa-aec-webrtc",
            "webrtc.noise_suppression = true",
            "libpipewire-module-loopback",
        ],
    )?;
    let source = block(&config, "source.props");
    has(source, &["node.name = \"echo-cancel-source\""])?;
    // 0 keeps every real microphone ahead of it.
    let priority = source.lines().find(|l| l.contains("priority.session"));
    assert_eq!(priority.map(str::trim), Some("priority.session = 0"));
    has(block(&config, "sink.props"), &["\"echo-cancel-sink\""])?;
    has(block(&config, "capture.props"), &["\"virtual-sink\""])?;
    let smart = regex::Regex::new(r"filter\.smart\s*=\s*true")?;
    assert!(!smart.is_match(&config), "it would take over the default");
    Ok(())
}

fn dualsense_microphone() -> Check {
    let card = "usr/share/alsa/ucm2/USB-Audio/Sony/DualSense-PS5";
    has(text(&format!("{card}.conf")), &["CaptureChannels=2"])?;
    let profile = text(&format!("{card}-HiFi.conf"));
    has(
        block(profile, "SectionDevice.\"Mic\""),
        &["CapturePCM \"hw:${CardId}\"", "Name \"dualsense_mono_in\""],
    )?;
    lacks(&profile.to_lowercase(), &["dsnoop", "exclusive"])?;

    let rules =
        sound_config("usr/share/wireplumber/wireplumber.conf.d/51-mios-dualsense-capture.conf");
    let properties = |node: &str| {
        let at = rules.find(node).unwrap_or_else(|| panic!("no {node}"));
        block(&rules[at..], "update-props")
    };
    let shared = [
        "node.exclusive = false",
        "session.suspend-timeout-seconds = 0",
    ];
    let usb = properties("~alsa_input.usb-Sony_Interactive_Entertainment_DualSense");
    has(usb, &shared)?;
    has(usb, &["api.alsa.use-ucm = true"])?;
    has(properties("~bluez_input"), &shared)?;
    has(
        properties("~bluez_card"),
        &["bluez5.auto-connect = [ \"hfp_hf\" \"hsp_hs\" \"a2dp_sink\" ]"],
    )
}

fn sound_packages() -> Check {
    for desktop in ["gnome", "gnome-flatpak-runtime", "hyprland"] {
        let packages = setting(&["packages", desktop, "pkgs"]).as_array().unwrap();
        for package in [
            "alsa-ucm",
            "pipewire-alsa",
            "pipewire-pulseaudio",
            "wireplumber",
        ] {
            let listed = packages.iter().any(|p| p.as_str() == Some(package));
            assert!(listed, "{desktop} lacks {package}");
        }
    }
    Ok(())
}

/// Voice programs such as Discord ask for these themselves; a rule here would take them away.
fn flatpak_sound() -> Check {
    let rules = text("usr/share/flatpak/overrides/global");
    let denied: Vec<&str> = ["sockets", "filesystems"]
        .iter()
        .flat_map(|key| unit_values(rules, "Context", key))
        .flat_map(|list| list.split(';'))
        .filter_map(|entry| entry.strip_prefix('!'))
        .collect();
    assert!(denied.contains(&"host"), "the rules were not read");
    for needed in [
        "pulseaudio",
        "xdg-run/pipewire-0",
        "xdg-run/pulse",
        "xdg-run",
    ] {
        assert!(!denied.contains(&needed), "{needed} is denied");
    }
    lacks(rules, &["xdg-run/pulse"])
}

/// Runs the bake's own portal step against the 1.5.0 sources, with stand-ins for the network,
/// the package tools and the compiler, whose "binary" is the source it was given.
fn portal_rebuild() -> Check {
    let bake = text("automation/65-bake-hyprland.sh");
    let from = bake.find("_xdph_bake() {").unwrap();
    let live = from + bake[from..].find("if [[ \"${MIOS_LIVE_APPLY").unwrap();
    let step = &bake[from..live + bake[live..].find("\nfi\n").unwrap() + 4];

    let value = |key| {
        let value = setting(&["desktop", "hyprland", "xdph", key]);
        value.as_str().unwrap()
    };
    assert_eq!(value("binary"), "/usr/libexec/xdg-desktop-portal-hyprland");
    let sources = format!("tests/fixtures/audio-sharing/xdph-{}", value("version"));
    let sources = repo().join(sources).display().to_string();
    let stand_ins = r#"set -euo pipefail
        say() { printf '%s\n' "$*"; }
        git() {
            [[ $1 == clone ]] || { command git "$@"; return; }
            say "clone $3 $7"; [[ ! -v NO_CLONE ]] || return 1; cp -r "$SOURCES" "${@: -1}"
        }
        cmake() {
            say "cmake $1"
            [[ $1 == --build ]] || { built_from=$2; return; }
            mkdir -p "$2"; cat "$built_from"/src/{*,*/*}.cpp > "$2/xdg-desktop-portal-hyprland"
            [[ ! -v NO_PICKER ]] || return 0
            mkdir "$2/hyprland-share-picker"; echo new > "$2/hyprland-share-picker/hyprland-share-picker"
        }
        pkg-config() {
            case "$*" in
            "--print-errors --exists hyprtoolkit >= 0.6.0") [[ ! -v NO_SDK ]] ;;
            "--exists hyprwayland-scanner") ;;
            *) return 2 ;;
            esac
        }
        ldd() { say "libhyprtoolkit.so.0 => ${LIBRARY:-/usr/lib64/libhyprtoolkit.so.0}"; }
        rpm() {
            case "$*" in
            -qa*) cat "$MADE/packages" ;;
            *hyprwayland-scanner*) return 1 ;;
            esac
        }
        dnf() { say "dnf $*"; }
    "#;
    let common = r#"mios_err() { say "$*"; }; mios_log() { say "$*"; }; mios_ok() { say "$*"; }; mios_warn() { say "$*"; }
        install_packages() { say "packages $1"; printf '%s\n' toolkit{,-devel,-headers,-static} >> "$MADE/packages"; }"#;
    let needed = setting(&["packages", "xdph-build", "pkgs"])
        .as_array()
        .unwrap();
    assert!(needed
        .iter()
        .any(|p| p.as_str() == Some("hyprtoolkit-devel")));
    let bake = |changes: &[(&str, &str)]| {
        let made = tempfile::tempdir().unwrap();
        write(&made.path().join("lib/common.sh"), common);
        write(&made.path().join("packages"), "bash\n");
        write(&made.path().join("portal"), "old");
        fs::create_dir(made.path().join("tmp")).unwrap();
        let mut command = run("bash")
            .args([
                "-c",
                &format!("{stand_ins}\n. \"$MADE/lib/common.sh\"\n{step}"),
            ])
            .env("MADE", made.path())
            .env("TMPDIR", made.path().join("tmp"))
            .env("SCRIPT_DIR", made.path())
            .env("SOURCES", &sources)
            .env("_rpm_source_root", repo())
            .env(
                "MIOS_DESKTOP_HYPRLAND_XDPH_BINARY",
                made.path().join("portal"),
            )
            .env(
                "MIOS_DESKTOP_HYPRLAND_XDPH_STOCK_PICKER",
                made.path().join("picker"),
            );
        for key in ["source_repository", "version", "patch"] {
            let name = format!("MIOS_DESKTOP_HYPRLAND_XDPH_{}", key.to_uppercase());
            command = command.env(&name, value(key));
        }
        for (name, value) in changes {
            command = command.env(name, value);
        }
        let done = command.done().unwrap();
        let read = |name| fs::read_to_string(made.path().join(name)).unwrap_or_default();
        (done, read("portal"), read("picker"))
    };

    let (done, portal, picker) = bake(&[]);
    assert_eq!(done.code, 0, "{}{}", done.out, done.err);
    assert_eq!(picker, "new\n");
    let clone = format!("clone v{} {}", value("version"), value("source_repository"));
    has(
        &done.out,
        &[
            &clone,
            "packages xdph-build",
            "cmake --build",
            // The library itself stays: the portal and the picker use it.
            "dnf -y remove --noautoremove toolkit-devel toolkit-headers toolkit-static\n",
            "installed PipeWire",
        ],
    )?;
    has(
        &portal,
        &[
            "bool CPipewireConnection::reconnect()",
            "PipeWire reconnect failed after a stale portal backend",
            "PipeWire pollfd hung up; waiting for reconnect",
            // A portal that stops is a failure to systemd.
            "return 1;\n}",
        ],
    )?;

    let broken = tempfile::tempdir()?;
    let patch = text(value("patch"));
    let at = |name: &str, content: &str| {
        let path = broken.path().join(name);
        write(&path, content);
        path.display().to_string()
    };
    let other = at(
        "other",
        &patch.replace("return {1, {}};", "return {9, {}};"),
    );
    let silent = at(
        "silent",
        &patch.replace("failed after a stale", "failed, stale"),
    );
    const PATCH: &str = "MIOS_DESKTOP_HYPRLAND_XDPH_PATCH";
    // Whether the installed portal is still the old one when the step stops.
    for (change, why, code, old) in [
        (
            (PATCH, ""),
            "is missing source_repository, version, patch",
            1,
            true,
        ),
        (
            (PATCH, "/no/such.patch"),
            "reconnect patch is missing",
            1,
            true,
        ),
        ((PATCH, &other[..]), "no longer applies to v1.5.0", 1, true),
        (
            (PATCH, &silent[..]),
            "is missing the reconnect fix",
            1,
            false,
        ),
        (
            ("NO_SDK", ""),
            "hyprtoolkit SDK unavailable or too old",
            1,
            true,
        ),
        (("NO_CLONE", ""), "xdph bake: clone of https://", 1, true),
        (
            ("NO_PICKER", ""),
            "hyprland-share-picker artifact missing",
            1,
            false,
        ),
        (
            ("LIBRARY", "not found"),
            "runtime closure broken for",
            1,
            false,
        ),
        (
            ("MIOS_LIVE_APPLY", "1"),
            "not rebuilt on a live host",
            0,
            true,
        ),
    ] {
        let (done, portal, _) = bake(&[change]);
        assert_eq!(done.code, code, "{why}: {}{}", done.out, done.err);
        has(&done.out, &[why])?;
        assert_eq!(portal == "old", old, "{why}");
        if change.0 == "NO_SDK" {
            has(&done.out, &["packages xdph-build"])?;
            lacks(&done.out, &["clone"])?;
        }
        if ["NO_SDK", "NO_CLONE"].contains(&change.0) {
            lacks(&done.out, &["cmake"])?;
        }
    }
    Ok(())
}

fn wake_word() -> Check {
    let unit = text("usr/lib/systemd/user/mios-wakeword.service");
    assert_eq!(
        unit_values(unit, "Unit", "PartOf"),
        ["graphical-session.target"]
    );
    let wanted = unit_values(unit, "Install", "WantedBy");
    has(&wanted.concat(), &["graphical-session.target"])?;
    let start = unit_values(unit, "Service", "ExecStart");
    assert_eq!(start, ["/usr/libexec/mios/audio/wakeword.py --daemon"]);
    let program = start[0].split(' ').next().unwrap();
    let target = fs::read_link(repo().join(&program[1..]))?;
    assert_eq!(target.file_name().unwrap(), "miosd");

    let report = |args: &[&str]| {
        let done = miosd("wakeword.py").args(args).args(["--json"]).done()?;
        let report: serde_json::Value = serde_json::from_str(&done.out)?;
        Ok::<_, Box<dyn std::error::Error>>((done.code, report))
    };
    for (args, state, frames, mock) in [
        (&["--status"][..], "idle", 0, false),
        (&["--mock", "--status"], "listening", 0, true),
        (&["--daemon", "--mock"], "listening", 10, true),
    ] {
        let (code, status) = report(args)?;
        let seen = (
            code,
            &status["state"],
            &status["processed_frames"],
            &status["mock"],
        );
        assert_eq!(
            seen,
            (0, &state.into(), &frames.into(), &mock.into()),
            "{args:?}"
        );
        for quiet in ["vad_active", "wakeword_detected"] {
            assert_eq!(status[quiet], false, "{args:?} {quiet}");
        }
        assert!(status["cpu_usage_pct"].is_number(), "{args:?}");
    }
    // 100 frames of 960 bytes, 3 s of quiet, and a cut one.
    let sound = tempfile::NamedTempFile::new()?;
    fs::write(sound.path(), [32, 0].repeat(48_010))?;
    let (code, heard) = report(&["--process-pcm", sound.path().to_str().unwrap()])?;
    assert_eq!((code, &heard["total_frames"]), (0, &100.into()));
    let found = (&heard["wakeword_detected"], &heard["detection_count"]);
    assert_eq!(found, (&false.into(), &0.into()));
    let status = &heard["pipeline_status"];
    assert_eq!(status["vad_active"], false);
    // Of one core, in a debug build.
    assert!(status["cpu_usage_pct"].as_f64().unwrap() < 5.0, "{status}");
    let (code, refused) = report(&["--process-pcm", "/no/a.wav"])?;
    assert_eq!(
        (code, &refused["error"]),
        (1, &"Audio file not found: /no/a.wav".into())
    );
    Ok(())
}

fn camera_launcher() -> Check {
    let camera = setting(&["remote", "rdp", "redirect", "camera"]);
    assert_eq!(camera.as_bool(), Some(true));
    let native = |key| setting(&["remote", "rdp", "native", key]);
    assert_eq!(native("camera_v4l2").as_bool(), Some(true));
    let library = native("camera_v4l2_library").as_str();
    assert_eq!(library, Some("/usr/lib64/pipewire-0.3/v4l2/libpw-v4l2.so"));
    let packages = setting(&["packages", "remote-desktop", "pkgs"])
        .as_array()
        .unwrap();
    assert!(packages.iter().any(|p| p.as_str() == Some("pipewire-v4l2")));

    let dir = tempfile::tempdir()?;
    let getter = repo().join("usr/libexec/mios/mios-toml-get");
    stand_in(
        dir.path(),
        "mios-toml-get",
        // This checkout's getter; the caller's program folder may hold no native one.
        &format!(
            "#!/bin/sh\nunset MIOS_NATIVE_BIN_DIR LD_PRELOAD\nexec '{}' \"$@\"\n",
            getter.display()
        ),
    );
    let library = dir.path().join("libpw-v4l2.so");
    fs::write(&library, "")?;
    let library = library.to_str().unwrap();
    let absent = format!("{library}.absent");
    let settings = dir.path().join("mios.toml");
    let launch = |args: &[&str]| {
        run(repo().join("usr/bin/mios-camera-v4l2"))
            .args(args)
            .path_first(dir.path())
            .env("MIOS_VENDOR_TOML", &settings)
            .env("MIOS_VENDOR_TOML_D", Path::new("/no/mios.d"))
            .env("MIOS_HOST_TOML", Path::new("/no/mios.toml"))
    };
    let show = ["sh", "-c", "printf %s \"${LD_PRELOAD:-none}\"; exit 7"];
    for (camera, compatible, library, reason) in [
        (true, true, library, None),
        (false, true, library, Some("remote.rdp.redirect.camera")),
        (true, false, library, Some("remote.rdp.native.camera_v4l2")),
        (true, true, &absent, Some("package pipewire-v4l2")),
        (true, true, "libpw-v4l2.so", Some("absolute path")),
    ] {
        write(
            &settings,
            &format!(
                "[remote.rdp.redirect]\ncamera = {camera}\n[remote.rdp.native]\n\
                 camera_v4l2 = {compatible}\ncamera_v4l2_library = \"{library}\"\n"
            ),
        );
        // The program always starts, and its exit code is kept.
        let program = launch(&show).done()?;
        let check = launch(&["--check"]).done()?;
        assert_eq!(program.code, 7, "{}", program.err);
        assert_eq!(program.out, if reason.is_none() { library } else { "none" });
        assert_eq!(check.code, if reason.is_none() { 0 } else { 3 });
        has(&program.err, &[reason.unwrap_or("")])?;
        has(&check.out, &[reason.unwrap_or(": active")])?;
        if reason.is_none() {
            let both = launch(&show).env("LD_PRELOAD", "/x/other.so").done()?;
            assert_eq!(both.out, format!("{library} /x/other.so"));
        }
    }
    for wrong in [&[][..], &["--bogus"]] {
        assert_eq!(launch(wrong).done()?.code, 2, "{wrong:?}");
    }
    Ok(())
}
