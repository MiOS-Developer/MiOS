// AI-hint: Live test of the 3D room with a made-up controller: it presses select and start, and a window goes to the whole screen and back.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, tools/native/mios-gen/src/nested_session.rs, usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch
use super::*;

/// The packet in which the input bridge tells the room about the pad: nothing held, and how often each of
/// select, start, south, fly, west, north, right and left bumper was pressed.
fn packet(nanoseconds: i64, presses: [u32; 8]) -> Vec<u8> {
    let head = [0x4D49_3344_u32, 1].map(u32::to_le_bytes).concat();
    let (sticks, held) = ([0; 16], [0; 4]);
    let presses = presses.map(u32::to_le_bytes).concat();
    [
        &head[..],
        &nanoseconds.to_le_bytes(),
        &sticks,
        &held,
        &presses,
    ]
    .concat()
}
/// The clock the room compares a packet with.
fn monotonic() -> i64 {
    extern "C" {
        fn clock_gettime(clock: i32, time: *mut [i64; 2]) -> i32;
    }
    let mut time = [0; 2];
    // SAFETY: a 64-bit timespec is two i64.
    assert_eq!(unsafe { clock_gettime(1, &mut time) }, 0);
    time[0] * 1_000_000_000 + time[1]
}
/// The last number the room's status gives for a field.
fn last(status: &str, field: &str) -> Fallible<u32> {
    let field = Regex::new(&format!(r"\b{field}=(\d+)"))?;
    let found = field.captures_iter(status).last();
    Ok(found.ok_or(format!("no {field} in the status"))?[1].parse()?)
}

fn pad_and_fullscreen() -> Check {
    // Its own /tmp keeps the person's pad out of the session.
    let plan = room::plan()?.set("desktop.nested", "private_tmp", "\"always\"");
    needs(&["alacritty"])?;
    let empty = plan.set("desktop.nested", "terminal_argv", "[\"true\"]");
    let mut s = empty.open()?;
    let instances = s.json("instances");
    let alone = instances.as_array().map(Vec::len) == Some(1);
    let own = instances[0]["instance"] == s.host.env["HYPRLAND_INSTANCE_SIGNATURE"];
    ensure(
        alone && own,
        "the session sees only its own compositor",
        &instances,
    )?;
    let outputs = s.json("monitors");
    let private = |one: &Value| {
        let name = one["name"].as_str().unwrap_or_default();
        name.starts_with("HEADLESS-") || name.starts_with("WAYLAND-")
    };
    let private = outputs
        .as_array()
        .is_some_and(|all| !all.is_empty() && all.iter().all(private));
    ensure(private, "no output is a real screen", &outputs)?;
    ensure(
        s.windows().is_empty(),
        "the session starts empty",
        s.windows(),
    )?;

    let pad = PathBuf::from(s.about["pad_state"].as_str().ok_or("no pad_state")?);
    let inside = pad.starts_with(&s.runtime);
    ensure(inside, "the pad's packet is the session's own", &pad)?;
    let mut presses = [0; 8];
    let send = |presses| -> Check {
        let new = pad.with_extension("test-tmp");
        fs::write(&new, packet(monotonic(), presses))?;
        Ok(fs::rename(new, &pad)?)
    };
    let status = || -> Fallible<String> {
        let bytes = fs::read(pad.with_file_name("hypr3d-status.txt"))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    send(presses)?;
    let class = "mios-session-regression";
    let mut terminal = s.command("alacritty");
    terminal.args(["--class", class, "--option", "window.opacity=0.75"]);
    s.opened(class, terminal.args(["-e", "sleep", "120"]))?;
    ensure(s.windows().len() == 1, "there is one window", s.windows())?;
    s.toggle_room()?;
    pause(1.5);
    for (button, field, modes) in [(1, "kbMode", 2), (0, "viewMode", 3)] {
        let wanted = (last(&status()?, field)? + 1) % modes;
        presses[button] += 1;
        send(presses)?;
        pause(0.6);
        let now = last(&status()?, field)?;
        ensure(
            now == wanted,
            &format!("a press sets {field} to {wanted}"),
            now,
        )?;
    }
    s.eval("hl.plugin.hypr3d.mode(\"camera\")")?;
    let fullscreen = || s.window(class).map(|window| window["fullscreen"].clone());
    for turn in 1..=3 {
        s.eval("hl.plugin.hypr3d.fullscreen()")?;
        pause(1.0);
        let whole = fullscreen() == Some(json!(2));
        ensure(
            whole,
            &format!("the window is fullscreen, turn {turn}"),
            fullscreen(),
        )?;
        s.eval("hl.plugin.hypr3d.toggle()")?;
        pause(1.0);
        ensure(s.in_room(), &format!("the room is back, turn {turn}"), ())?;
        let normal = fullscreen() == Some(json!(0));
        ensure(
            normal,
            &format!("the window is as before, turn {turn}"),
            fullscreen(),
        )?;
    }
    s.eval("hl.plugin.hypr3d.close()")?;
    pause(1.0);
    ensure(s.alive(), "the compositor survived", ())?;
    s.close()
}

pub const CASES: &[Case] = &[
    (
        "live room: pad buttons and fullscreen keep the session alive",
        pad_and_fullscreen,
    ),
    (
        "the pad's packet and the room's status are read right",
        || {
            let packet = packet(-2, [1, 2, 3, 4, 5, 6, 7, 8]);
            assert_eq!(packet.len(), 68);
            assert_eq!(packet[..8], *b"D3IM\x01\0\0\0");
            assert_eq!(packet[8..16], (-2_i64).to_le_bytes());
            assert!(packet[16..36].iter().all(|byte| *byte == 0));
            let presses: Vec<u8> = packet[36..].iter().step_by(4).copied().collect();
            assert_eq!(presses, [1, 2, 3, 4, 5, 6, 7, 8]);
            // The time of a packet: it runs, and in nanoseconds.
            let before = monotonic();
            pause(0.02);
            assert!((20_000_000..5_000_000_000).contains(&(monotonic() - before)));
            let status = "active=1 viewMode=1 kbMode=0\nactive=1 viewMode=2 kbMode=1 oldkbMode=7\n";
            assert_eq!((last(status, "kbMode")?, last(status, "viewMode")?), (1, 2));
            assert!(last(status, "Mode").is_err() && last("", "kbMode").is_err());
            Ok(())
        },
    ),
];
