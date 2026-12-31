// AI-hint: Live test of a controller in the 3D room: the packet that the input service writes switches the keyboard mode and the view, and the way back from fullscreen keeps the session alive.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tools/native/mios-inputd/src/router.rs, usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch
use super::*;

const CLASS: &str = "mios-session-regression";
/// Where each press is counted in the packet.
const VIEW: usize = 0;
const KEYBOARD: usize = 1;

fn within(seconds: f64, mut holds: impl FnMut() -> bool) -> bool {
    wait(seconds, || holds().then_some(())).is_some()
}
/// What a session must leave alone: the running compositor, the document portal, the user's settings.
fn outside() -> String {
    let look = "pgrep -x Hyprland -o; sha256sum ~/.config/mios/mios.toml 2>/dev/null
grep -c \" $XDG_RUNTIME_DIR/doc .*fuse.portal\" /proc/self/mountinfo";
    let told = Command::new("sh").args(["-c", look]).output().unwrap();
    String::from_utf8(told.stdout).unwrap()
}
/// The clock that the room compares a packet's age with.
fn monotonic() -> i64 {
    extern "C" {
        fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
    }
    let mut time = [0; 2];
    // SAFETY: a timespec is two 64-bit numbers on the 64-bit systems MiOS runs on.
    assert_eq!(unsafe { clock_gettime(1, &mut time) }, 0);
    time[0] * 1_000_000_000 + time[1]
}
/// Writes a packet with resting sticks and these counts, whole at once as the input service does.
fn send(packet: &Path, presses: &[u32; 8]) -> Check {
    let mut bytes = [0x4d49_3344u32, 1].map(u32::to_le_bytes).concat();
    bytes.extend(monotonic().to_le_bytes());
    bytes.extend([0; 20]);
    bytes.extend(presses.iter().flat_map(|count| count.to_le_bytes()));
    let new = packet.with_extension("test-tmp");
    fs::write(&new, bytes)?;
    Ok(fs::rename(new, packet)?)
}
/// The last value of a field in the room's status file.
fn last(status: &str, field: &str) -> Option<u32> {
    let field = Regex::new(&format!(r"\b{field}=(\d+)")).unwrap();
    field.captures_iter(status).last()?[1].parse().ok()
}

/// The whole case, in a session with nothing open but the room's plugin at hand.
fn modes_and_return(s: &mut Session) -> Check {
    let packet = s.about["pad_state"].as_str();
    let packet = PathBuf::from(packet.ok_or("the session has no packet of its own")?);
    if !packet.starts_with(&s.runtime) {
        return Err(format!("{packet:?} is not the session's").into());
    }
    let ours = |m: &Value| {
        let name = m["name"].as_str().unwrap_or_default();
        name.starts_with("HEADLESS-") || name.starts_with("WAYLAND-")
    };
    let monitors = s.json("monitors");
    assert!(monitors.as_array().unwrap().iter().all(ours), "{monitors}");
    let empty = s.json("clients");
    assert!(empty == json!([]), "other windows are open: {empty}");
    let status = packet.with_file_name("hypr3d-status.txt");
    let told = |field: &str| {
        let status = fs::read(&status).unwrap_or_default();
        last(&String::from_utf8_lossy(&status), field)
    };

    let mut presses = [0; 8];
    send(&packet, &presses)?;
    let mut window = s.command("alacritty");
    window.args(["--class", CLASS, "--option", "window.opacity=0.75"]);
    s.opened(CLASS, window.args(["-e", "sleep", "120"]))?;
    assert_eq!(s.windows().len(), 1);
    // The desktop's own key loads the plugin; its verbs close and open the room again.
    s.toggle_room()?;
    for (verb, open) in [("close", false), ("open", true)] {
        s.eval(&format!("hl.plugin.hypr3d.{verb}()"))?;
        let done = within(10.0, || s.in_room() == open);
        assert!(done, "{verb} does not work");
        pause(1.5);
    }
    for (field, press, modes) in [("kbMode", KEYBOARD, 2), ("viewMode", VIEW, 3)] {
        let before = wait(3.0, || told(field)).ok_or(format!("no {field}"))?;
        presses[press] += 1;
        send(&packet, &presses)?;
        // One press is one step, however long the packet stays.
        let wanted = Some((before + 1) % modes);
        within(3.0, || told(field) == wanted);
        pause(0.6);
        let after = told(field);
        assert!(after == wanted, "{field}: from {before} to {after:?}");
    }
    s.eval("hl.plugin.hypr3d.mode(\"camera\")")?;
    let fullscreen = |s: &Session| s.window(CLASS).map(|w| w["fullscreen"].clone());
    for round in 1..=3 {
        for (verb, state) in [("fullscreen", 2), ("toggle", 0)] {
            s.eval(&format!("hl.plugin.hypr3d.{verb}()"))?;
            let wanted = Some(json!(state));
            within(3.0, || fullscreen(s) == wanted);
            pause(1.0);
            let seen = fullscreen(s);
            assert!(
                seen == wanted,
                "round {round}, {verb}: fullscreen is {seen:?}"
            );
        }
        assert!(s.in_room(), "round {round}: the room is gone");
    }
    s.eval("hl.plugin.hypr3d.close()")?;
    let closed = within(10.0, || !s.in_room());
    assert!(closed && s.alive(), "the room does not close");
    Ok(())
}
fn controller() -> Check {
    Host::here()?;
    let path = format!("{:?}", plugin("hypr3d")?);
    needs(&["alacritty"])?;
    let before = outside();
    let nested = "desktop.nested";
    let plan = Plan::default().set("desktop.hyprland.hypr3d", "path", &path);
    let plan = plan.set(nested, "terminal_argv", "[\"true\"]");
    let plan = plan.set("desktop.hyprland.hypr3d.spawn", "enabled", "false");
    // A session with a seat has its own /tmp, and so its own packet.
    let plan = plan.args(&["--layout", "pip", "--seat", "room-pad"]);
    let mut s = plan.open()?;
    modes_and_return(&mut s)?;
    let runtime = s.runtime.clone();
    s.close()?;
    assert!(within(15.0, || !runtime.exists()), "it left {runtime:?}");
    assert_eq!(outside(), before);
    Ok(())
}

/// A launcher whose session is a room made of files; `$FAULT` names what goes wrong in it.
const LAUNCHER: &str = r#"#!/bin/sh
[ "$1" = nested-session ] || { hyprctl eval 'toggle()'; exit; }
d=$XDG_RUNTIME_DIR/mios-nested-desktop-$$
mkdir -p "$d/tmp"; echo 0 >"$ROOM/full"
count() { od -An -tu4 -j"$1" -N4 "$d/tmp/pad.bin" | tr -d ' '; }
while sleep .05; do
  [ "$(od -An -tx4 -N8 "$d/tmp/pad.bin" 2>&1)" = ' 4d493344 00000001' ] || continue
  k=$(count 40) v=$(count 36)
  [ "$FAULT" = deaf ] && k=0
  [ "$FAULT" = twice ] && v=$((v * 2))
  echo "viewMode=$((v % 3)) kbMode=$((k % 2))" >>"$d/tmp/hypr3d-status.txt"
done & c=$!
trap 'kill $c 2>/dev/null; rm -r "$d"; exit 0' TERM
printf '{"runtime":"%s","pad_state":"%s","parent_window":"0x1","instance":{"pid":%s,"instance":"inner","wl_socket":"wl-9"}}' "$d" "$d/tmp/pad.bin" "$c" >"$d/s"
mv "$d/s" "$d/session.json"; wait $c; rm -r "$d"
"#;
const HYPRCTL: &str = r#"#!/bin/sh
cd "$ROOM" || exit
case "$*" in
*monitors*) echo '[{"name":"WAYLAND-1","width":300,"height":200,"scale":1.0}]' ;;
*clients) [ -e window ] && echo "[{\"address\":\"0x5\",\"class\":\"mios-session-regression\",\"fullscreen\":$(cat full)}]" || echo '[]' ;;
*'active()'*) [ -e open ] && echo 'error: true' || echo 'error: false' ;;
*'open()'*) touch open ;;
*'close()'*) rm -f open ;;
*'fullscreen()'*) echo 2 >full ;;
*'toggle()'*)
  if [ "$(cat full)" = 2 ]; then
    [ "$FAULT" = stuck ] || echo 0 >full
    [ "$FAULT" = gone ] && rm open
  elif [ -e open ]; then rm open; else touch open; fi ;;
esac
exit 0
"#;
/// The case in that made-up room: what it says of this fault.
fn made_up(fault: &str) -> Fallible<Check> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name).display().to_string();
    let bin = dir.path().join("bin");
    stand_in(&bin, "hyprctl", HYPRCTL);
    let window = "#!/bin/sh\ntouch \"$ROOM/window\"; exec sleep 120\n";
    stand_in(&bin, "alacritty", window);
    let path = format!("{}:{}", at("bin"), std::env::var("PATH")?);
    let env = [
        ("PATH", path.as_str()),
        ("ROOM", &at("")),
        ("FAULT", fault),
        ("XDG_RUNTIME_DIR", &at("")),
        ("WAYLAND_DISPLAY", "wl-0"),
        ("HYPRLAND_INSTANCE_SIGNATURE", "outer"),
    ];
    let host = Host {
        env: env.map(|(k, v)| (k.into(), v.into())).into(),
        launcher: stand_in(&bin, "mios-gen", LAUNCHER),
    };
    let mut s = Session::begin(host, Plan::default(), None)?;
    let judge = std::panic::AssertUnwindSafe(|| modes_and_return(&mut s));
    let told = std::panic::catch_unwind(judge);
    let told = told.unwrap_or_else(|why| {
        let why = why.downcast_ref::<String>().cloned();
        Err(why.unwrap_or("it panicked".into()).into())
    });
    s.close()?;
    Ok(told)
}

pub const CASES: &[Case] = &[
    (
        "live room: controller modes, back from fullscreen",
        controller,
    ),
    ("a controller in the room is judged right", || {
        let status = "viewMode=1 kbMode=0\nrender: 2\nviewMode=12 mykbMode=5\n";
        let seen = ["viewMode", "kbMode", "posture"].map(|field| last(status, field));
        assert_eq!(seen, [Some(12), Some(0), None]);
        made_up("")??;
        for (fault, why) in [
            ("deaf", "kbMode: from 0 to Some(0)"),
            ("twice", "viewMode: from 0 to Some(2)"),
            ("stuck", "round 1, toggle: fullscreen is"),
            ("gone", "round 1: the room is gone"),
        ] {
            let told = made_up(fault)?.err().ok_or(format!("{fault} passes"))?;
            has(&told.to_string(), &[why])?;
        }
        Ok(())
    }),
];
