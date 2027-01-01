// AI-hint: Live test of the agent's virtual controller: given to a nested session it walks and turns the 3D room's camera with eased speed, where a raw stick jumps to speed and an unassigned pad moves nothing.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/inputd.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/room.rs, tools/native/mios-inputd/src/vpad.rs, tools/native/mios-inputd/src/nested.rs, tools/native/mios-gen/src/nested_session.rs, usr/share/mios/mios.toml
//! Every pad has a test's name, and this case or the session's bridge holds it alone whenever it moves.
use super::*;
use room::{number, sampled, settled};

/// An agent's pad, driven with `mios-inputd vpad`. Dropping it removes the pad and its logs.
struct Agent<'a> {
    inputd: &'a Inputd,
    host: Host,
    key: String,
}
impl Agent<'_> {
    /// One request, such as "stick --stick left --y -1", and its answer.
    fn ask(&self, request: &str) -> Fallible<Value> {
        let mut vpad = self.inputd.on(&self.host);
        vpad.arg("vpad").args(request.split(' '));
        vpad.args(["--pad", &self.key]);
        let mut vpad = vpad.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let ended = wait(40.0, || vpad.try_wait().ok().flatten());
        end(&mut vpad, 0.0);
        ensure(ended.is_some(), "vpad answers in 40 s", request)?;
        let told = vpad.wait_with_output()?;
        if !told.status.success() {
            let why = String::from_utf8_lossy(&told.stderr);
            return Err(format!("vpad {request}: {why}").into());
        }
        Ok(serde_json::from_slice(&told.stdout)?)
    }
    /// A log of the pad: "" or "-bridge".
    fn log(&self, of: &str) -> PathBuf {
        let folder = Path::new(&self.host.env["XDG_RUNTIME_DIR"]).join("mios-inputd/vpad");
        folder.join(format!("{}{of}.log", self.key))
    }
}
impl Drop for Agent<'_> {
    fn drop(&mut self) {
        self.ask("destroy").ok();
        for of in ["", "-bridge"] {
            fs::remove_file(self.log(of)).ok();
        }
    }
}

/// Where the camera is and looks: x, z and yaw.
type Camera = [f64; 3];
/// What counts as movement between two looks.
type Distance = fn(Camera, Camera) -> f64;
fn camera(s: &Session) -> Option<Camera> {
    let camera = s.room()?["camera"].clone();
    Some(["x", "z", "yaw"].map(|key| number(&camera, key)))
}
/// The camera over this time, with the second of each look.
fn record(s: &Session, seconds: f64) -> Vec<(f64, Camera)> {
    let start = Instant::now();
    let look = || {
        let seen = camera(s).map(|now| (start.elapsed().as_secs_f64(), now));
        pause(0.015);
        seen
    };
    sampled(seconds, look).into_iter().flatten().collect()
}
fn walked(from: Camera, to: Camera) -> f64 {
    (to[0] - from[0]).hypot(to[1] - from[1])
}
fn turned(from: Camera, to: Camera) -> f64 {
    (to[2] - from[2]).abs()
}
/// How far from here to the last look.
fn since(from: Camera, seen: &[(f64, Camera)], far: Distance) -> f64 {
    seen.last().map_or(f64::NAN, |last| far(from, last.1))
}
/// The top speed, and the seconds from 5% to 80% of it and back; not a number if it never got there.
#[derive(Debug)]
struct Ramp {
    peak: f64,
    rise: f64,
    fall: f64,
}
fn ramp(seen: &[(f64, Camera)], far: Distance) -> Ramp {
    let steps = seen.windows(2).map(|pair| {
        let [(before, from), (now, to)] = [pair[0], pair[1]];
        (now, far(from, to) / (now - before).max(1e-3))
    });
    let steps: Vec<(f64, f64)> = steps.collect();
    // The average speed of three steps.
    let speeds = (0..steps.len()).map(|at| {
        let last = &steps[at.saturating_sub(2)..=at];
        let sum: f64 = last.iter().map(|step| step.1).sum();
        (steps[at].0, sum / last.len() as f64)
    });
    let speeds: Vec<(f64, f64)> = speeds.collect();
    let peak = speeds.iter().map(|step| step.1).fold(0.0, f64::max);
    let fast = |step: &&(f64, f64)| peak > 0.0 && step.1 >= 0.8 * peak;
    let time = |step: Option<&(f64, f64)>| step.map_or(f64::NAN, |step| step.0);
    let start = time(speeds.iter().find(|step| step.1 >= 0.05 * peak));
    let last = time(speeds.iter().rfind(fast));
    let slow = |step: &&(f64, f64)| step.0 > last && step.1 < 0.05 * peak;
    let rise = time(speeds.iter().find(fast)) - start;
    let fall = time(speeds.iter().find(slow)) - last;
    Ramp { peak, rise, fall }
}

fn walks_and_turns() -> Check {
    let plan = room::plan()?;
    nested::uinput()?;
    let (host, turn) = (Host::here()?, turn());
    let inputd = Inputd::new(&Plan::default().settings)?;
    let agent = Agent {
        inputd: &inputd,
        host: host.clone(),
        key: format!("vpl{}", std::process::id() % 100_000),
    };
    let made = agent.ask("create --fixture")?;
    let node = made["created"]["path"].as_str();
    let node = PathBuf::from(node.ok_or(format!("no pad was made: {made}"))?);
    let pad = Pad::new("dualsense")?;
    let nodes = [node, pad.node.clone()];
    // Nobody else reads the pads until the session's bridge has them.
    let hold = |node: &PathBuf| grab(node)?.ok_or("another program has the pad".into());
    let held: Vec<fs::File> = nodes.iter().map(hold).collect::<Fallible<_>>()?;
    let paths = nodes.each_ref().map(|node| node.display().to_string());
    let [a, b] = &paths;
    let args = ["--layout", "pip", "--seat", &agent.key];
    let plan = plan.args(&[&args[..], &["--device", a, "--device", b]].concat());
    let s = Session::begin(host, plan, Some(turn))?;
    // The pads go before the session, also when a check fails.
    let (s, agent, mut pad) = (s, agent, pad);

    ensure(s.about["layout"] == "pip", "it is a PiP", &s.about)?;
    let devices = s.about["devices"].as_array().into_iter().flatten();
    let mut devices: Vec<&Value> = devices.map(|one| &one["path"]).collect();
    devices.sort_by_key(|path| **path != **a);
    ensure(devices == paths.each_ref(), "it has the two pads", &devices)?;
    let packet = s.about["pad_state"].as_str().unwrap_or_default();
    let own = Path::new(packet).starts_with(&s.runtime);
    ensure(own, "its room has a pad packet of its own", packet)?;
    s.toggle_room()?;
    let open = || s.room().is_some_and(|room| settled(&room));
    until(10.0, "the room is open and has the controls", open)?;
    let now = || camera(&s).ok_or("the room does not describe itself");

    let before = now()?;
    agent.ask("stick --stick left --y -1 --ms 300 --hold-ms 500")?;
    let moved = since(before, &record(&s, 1.5), walked);
    ensure(moved < 0.02, "a pad without a session moves nothing", moved)?;
    agent.ask("release --ms 80 --wait")?;
    drop(held);
    let assigned = agent.ask("assign")?;
    let ours = assigned["assigned"] == agent.key.as_str();
    ensure(ours, "the pad is the session's", &assigned)?;
    let log = || fs::read_to_string(agent.log("-bridge")).unwrap_or_default();
    let owned = || log().matches(r#""mode":"bridge""#).count();
    wait(10.0, || (owned() >= 2).then_some(()));
    let follows = log().contains(r#""nested":"follow""#);
    let what = "the bridge follows the session and has both pads";
    ensure(follows && owned() == 2, what, log())?;
    for node in &nodes {
        ensure(grab(node)?.is_none(), "only the bridge reads the pad", node)?;
    }
    pause(1.0);

    let from = now()?;
    agent.ask("stick --stick left --y -1 --ms 1000 --hold-ms 600")?;
    let walk = record(&s, 3.2);
    let far = since(from, &walk, walked);
    let to = walk.last().ok_or("no camera")?.1;
    let ahead = (to[0] - from[0]) * from[2].sin() - (to[1] - from[1]) * from[2].cos();
    let forward = far > 0.5 && ahead > 0.9 * far;
    ensure(forward, "the left stick walks forward", (far, ahead))?;
    let walk = ramp(&walk, walked);
    let eased = walk.rise >= 0.25 && walk.fall >= 0.25;
    ensure(eased, "the walk starts and stops gradually", &walk)?;

    let from = now()?;
    agent.ask("stick --stick right --x 0.6 --ms 900 --hold-ms 400")?;
    let turn = record(&s, 2.8);
    let angle = since(from, &turn, turned);
    let turn = ramp(&turn, turned);
    let eased = angle > 0.2 && turn.rise >= 0.2;
    ensure(eased, "the right stick turns gradually", (angle, &turn))?;

    // The same bridge and room with a stick that jumps.
    pause(0.5);
    // As far as above: all the way, and 0.6 of it.
    for (axis, value, seconds, far, eased, gap) in [
        (1, -32767, 1.2, walked as Distance, &walk, 0.15),
        (3, 19660, 1.0, turned, &turn, 0.1),
    ] {
        pad.send(&[(AXIS, axis, value)])?;
        let raw = ramp(&record(&s, seconds), far);
        pad.send(&[(AXIS, axis, 0)])?;
        pause(0.8);
        let faster = raw.rise + gap < eased.rise;
        ensure(faster, "a raw stick is at speed sooner", (raw, eased))?;
    }

    s.toggle_room()?;
    agent.ask("destroy")?;
    remove(pad)?;
    nested::finish(s)
}

// Rows that need no desktop.

/// Three seconds of a camera that speeds up for so long, goes on, and stops as slowly.
fn drive(ease: f64) -> Vec<(f64, Camera)> {
    let mut at = 0.0;
    let looks = (0..150).map(|look| f64::from(look) * 0.02);
    let looks = looks.map(|time| {
        let speed = (time - 0.2).min(2.6 - time) / ease;
        at += 1.5 * speed.clamp(0.0, 1.0) * 0.02;
        (time, [0.6 * at, -0.8 * at, -at])
    });
    looks.collect()
}
fn judges_speed() -> Check {
    let (eased, raw) = (drive(0.8), drive(0.01));
    for far in [walked, turned] {
        let (slow, fast) = (ramp(&eased, far), ramp(&raw, far));
        assert!((slow.peak - 1.5).abs() < 1e-6, "{slow:?}");
        // 5% to 80% of 0.8 seconds.
        for seconds in [slow.rise, slow.fall] {
            assert!((seconds - 0.6).abs() < 0.05, "{slow:?}");
        }
        assert!(fast.rise + 0.15 < slow.rise && fast.fall < 0.1, "{fast:?}");
        // One that still moves never stopped, and one that stands never started.
        assert!(ramp(&raw[..60], far).fall.is_nan());
        let still = ramp(&raw[..5], far);
        assert!(still.peak == 0.0 && still.rise.is_nan());
        assert!(ramp(&[], far).rise.is_nan());
    }
    let far = since([0.0; 3], &eased, walked);
    assert!((far - since([0.0; 3], &eased, turned)).abs() < 1e-9 && far > 2.0);
    Ok(())
}
/// mios-inputd understands every request, and says that there is no such pad.
fn asks_a_pad() -> Check {
    let dir = tempfile::tempdir()?;
    let inputd = Inputd::new(&Plan::default().settings)?;
    let runtime = dir.path().display().to_string();
    let agent = Agent {
        inputd: &inputd,
        host: Host {
            env: [("XDG_RUNTIME_DIR".into(), runtime)].into(),
            launcher: PathBuf::new(),
        },
        key: "none".into(),
    };
    assert_eq!(agent.ask("list")?, json!([]));
    for request in [
        "stick --stick left --y -1 --ms 300 --hold-ms 500",
        "stick --stick right --x 0.6 --ms 900 --hold-ms 400",
        "release --ms 80 --wait",
        "assign",
        "destroy",
    ] {
        let why = agent.ask(request).unwrap_err().to_string();
        has(&why, &["pad none", "create it with"])?;
    }
    let why = agent.ask("stick --side-step 1").unwrap_err();
    has(&why.to_string(), &["unexpected argument"])?;
    write(&agent.log("-bridge"), "x");
    let log = dir.path().join("mios-inputd/vpad/none-bridge.log");
    assert!(log.exists());
    drop(agent);
    assert!(!log.exists());
    Ok(())
}

pub const CASES: &[Case] = &[
    ("an agent's pad walks and turns the camera", walks_and_turns),
    ("a gradual start is told from a jump", judges_speed),
    ("an agent's pad is asked in words it knows", asks_a_pad),
];
