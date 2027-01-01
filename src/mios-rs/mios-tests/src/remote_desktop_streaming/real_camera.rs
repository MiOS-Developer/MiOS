// AI-hint: Opt-in checks of a phone's camera over RDP: the server's own test program sends synthetic pictures, and PipeWire, a camera picker, a V4L2 program and OBS in a private session read them, or must not.
// AI-related: src/mios-rdp-server/crates/mios-rdp-server/src/remote_camera.rs, src/mios-rdp-server/crates/mios-rdp-server/src/obs_camera.rs, tests/fixtures/mios-rdp/camlab.sh, usr/bin/mios-camera-v4l2, usr/share/doc/mios/remote-camera.md
use super::stage::uid;
use crate::support::*;
use serde_json::{from_str, Value};
use std::path::PathBuf;

const TEST: &str = "remote_camera::tests::camera_drdynvc_to_native_video_consumer";

/// What one situation changes; the keys are those of MIOS_RDP_CAMERA_TEST_*.
type Situation = (&'static str, &'static [(&'static str, &'static str)]);
const SITUATIONS: &[Situation] = &[
    ("raw", &[("FORMAT", "i420")]),
    ("H.264", &[("FORMAT", "h264")]),
    ("MJPEG", &[("FORMAT", "mjpg"), ("REMOVE", "1")]),
    (
        "closed while it is listed",
        &[("FORMAT", "i420"), ("REMOVE", "enum")],
    ),
    (
        "portrait",
        &[("FORMAT", "h264"), ("PORTRAIT", "1"), ("OBS", "1")],
    ),
    (
        "portrait, turned by the sender",
        &[("FORMAT", "h264"), ("PORTRAIT", "1"), ("TRANSPOSED", "1")],
    ),
    (
        "portrait, sent larger",
        &[("FORMAT", "h264"), ("PORTRAIT", "1"), ("LARGE_CODED", "1")],
    ),
    // A killed decoder starts again with the same camera, unless it may not.
    (
        "decoder killed",
        &[
            ("FORMAT", "h264"),
            ("KILL_PROVIDER", "1"),
            ("PROVIDER_RESTARTS", "3"),
        ],
    ),
    (
        "decoder killed for good",
        &[
            ("FORMAT", "h264"),
            ("KILL_PROVIDER", "1"),
            ("PROVIDER_RESTARTS", "0"),
        ],
    ),
    ("no V4L2", &[("FORMAT", "h264"), ("V4L2", "0")]),
];

#[test]
#[ignore = "needs the camera lab, MIOS_RDP_CAMERA_LIVE=1 and MIOS_RDP_CAMERA_TEST_BINARY (usr/share/doc/mios/remote-camera.md)"]
fn real_camera_reaches_the_programs_that_may_see_it() {
    let var = |name: &str| std::env::var(name).ok();
    assert!(
        uid() != 0 && var("MIOS_RDP_CAMERA_LIVE").as_deref() == Some("1"),
        "run it as the desktop's own user"
    );
    let runtime = var("MIOS_RDP_CAMERA_TEST_RUNTIME")
        .expect("MIOS_RDP_CAMERA_TEST_RUNTIME: the lab's runtime folder");
    let runtime = PathBuf::from(runtime).canonicalize().unwrap();
    assert_ne!(
        runtime,
        PathBuf::from(format!("/run/user/{}", uid())),
        "test cameras stay out of the person's own session"
    );
    assert!(runtime.join("pipewire-0").exists(), "the lab is not up");
    let program = var("MIOS_RDP_CAMERA_TEST_BINARY")
        .expect("MIOS_RDP_CAMERA_TEST_BINARY: the server's compiled unit tests");
    let listed = run(&program).args(["--list"]).ok().unwrap();
    assert!(
        listed.contains(&format!("{TEST}: test")),
        "{program} is not the server's test program"
    );
    let (picker, v4l2, no_v4l2, library, obs) = (
        var("MIOS_RDP_CAMERA_TEST_PICKER_CMD"),
        var("MIOS_RDP_CAMERA_TEST_V4L2_CMD"),
        var("MIOS_RDP_CAMERA_TEST_V4L2_OFF_CMD"),
        var("MIOS_RDP_CAMERA_TEST_V4L2_LIBRARY"),
        var("MIOS_RDP_CAMERA_TEST_OBS").as_deref() == Some("1"),
    );
    for (name, changes) in SITUATIONS {
        let has = |key: &str, value: &str| changes.contains(&(key, value));
        let off = has("V4L2", "0");
        let launcher = if off { &no_v4l2 } else { &v4l2 };
        let mut ask = run(&program)
            .args([
                "--ignored",
                "--exact",
                TEST,
                "--nocapture",
                "--test-threads=1",
            ])
            .limit(180);
        let (mine, kept) = (
            "MIOS_RDP_CAMERA_TEST_",
            [
                "PICKER_CMD",
                "V4L2_LIBRARY",
                "OBS_LIBRARY",
                "OBS_PLUGINS",
                "OBS_GRAPHICS",
            ],
        );
        let passes = |key: &str| key.strip_prefix(mine).is_none_or(|key| kept.contains(&key));
        for (key, value) in std::env::vars().filter(|(key, _)| passes(key)) {
            ask = ask.env(&key, value);
        }
        ask = ask
            .env("PIPEWIRE_RUNTIME_DIR", &runtime)
            .env("MIOS_RDP_CAMERA_TEST_RUNTIME", &runtime);
        for (key, value) in changes.iter().filter(|(key, _)| *key != "OBS" || obs) {
            ask = ask.env(&format!("MIOS_RDP_CAMERA_TEST_{key}"), value);
        }
        if let Some(launcher) = launcher {
            ask = ask.env("MIOS_RDP_CAMERA_TEST_V4L2_CMD", launcher);
        }
        let done = ask.done().unwrap();
        let said = format!("{name}: {}{}", done.out, done.err);
        assert!(
            done.code == 0 && done.out.contains("1 passed; 0 failed"),
            "{said}"
        );
        let proof: Vec<&str> = done
            .out
            .lines()
            .filter_map(|l| Some(l.split_once("MIOS_CAMERA_NATIVE_PROOF ")?.1))
            .collect();
        assert_eq!(proof.len(), 1, "{said}");
        let proof: Value = from_str(proof[0]).unwrap();
        let is = |path: &str, value: Value| {
            assert_eq!(proof.pointer(path), Some(&value), "{name} {path}: {proof}")
        };
        for (path, value) in [
            ("/frames", 12.into()),
            ("/bytes", 1_382_400.into()),
            ("/advertised_video_format", true.into()),
            ("/consumer_dimensions_forced", false.into()),
            ("/native_format", "BGRA".into()),
            ("/source/native_format", "BGRA".into()),
            ("/permission_controls", true.into()),
            ("/consumer_idle_deactivates", true.into()),
            ("/consumer_reopen_resumes", true.into()),
            ("/disconnect_cleanup", true.into()),
            ("/picker_node/media.role", "Camera".into()),
            (
                "/picker_node/node.description",
                "Synthetic camera (MiOS RDP)".into(),
            ),
        ] {
            is(path, value);
        }
        if has("OBS", "1") && obs {
            is("/installed_obs_consumer", true.into());
        }
        if picker.is_some() {
            is("/portal_camera", true.into());
        }
        if launcher.is_some() && off {
            is("/v4l2/refused", true.into());
            is("/source/consumers/v4l2", false.into());
        } else if launcher.is_some() {
            is("/v4l2/frames", 12.into());
            assert!(proof["v4l2"]["bytes"].as_u64() > Some(0), "{proof}");
            if library.is_some() {
                is("/source/consumers/v4l2", true.into());
            }
        }
        if has("PROVIDER_RESTARTS", "3") {
            is("/provider_restart/restarts", 1.into());
            is("/provider_restart/native_after_restart", true.into());
        } else if has("PROVIDER_RESTARTS", "0") {
            is("/provider_restart/camera_closed", true.into());
            is("/provider_restart/restarts", 0.into());
        }
        // Refused by the person, and not forwarded at all.
        let refused = proof["negatives"].as_array().unwrap();
        assert_eq!(refused.len(), 2, "{proof}");
        for none in refused {
            assert!(
                none["picker_nodes"] == 0 && none["native_frames"] == 0,
                "{none}"
            );
            assert!(picker.is_none() || none["portal_camera"] == false, "{none}");
            assert!(launcher.is_none() || none["v4l2_frames"] == 0, "{none}");
        }
        println!(
            "{name}: {} frames, v4l2 {}, obs {}",
            proof["frames"], proof["v4l2"], proof["installed_obs_consumer"]
        );
    }
}
