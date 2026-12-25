// AI-hint: Runs the built mios-inputd on a copy of the shipped settings: check, resolve-action, dispatch, normalize, map and vm-action.
// AI-related: tools/native/mios-inputd/src/main.rs, tools/native/mios-inputd/src/vm.rs, tools/native/mios-inputd/src/config.rs, usr/share/mios/mios.toml
use serde_json::Value;
use std::{path::Path, process::Command};

const SHIPPED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../usr/share/mios/mios.toml"
);

/// Exit code, output and errors, with nothing of the caller's settings or session.
fn inputd(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-inputd"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("XDG_RUNTIME_DIR", root)
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        out.status.code().unwrap(),
        text(out.stdout),
        text(out.stderr),
    )
}

#[test]
fn the_shipped_bindings_work_and_wrong_ones_are_refused() {
    let shipped = std::fs::read_to_string(SHIPPED).unwrap();
    let with = |from: &str, to: &str| {
        assert_eq!(shipped.matches(from).count(), 1, "{from}");
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("usr/share/mios");
        std::fs::create_dir_all(&dir).unwrap();
        let actions = "[keybindings.global.action_argv]\n";
        assert_eq!(shipped.matches(actions).count(), 1);
        let text = shipped.replace(from, to).replace(
            actions,
            &format!("{actions}\"mios:test-true\" = [\"/bin/true\"]\n\"mios:test-three\" = [\"/bin/sh\", \"-c\", \"exit 3\"]\n"),
        );
        std::fs::write(dir.join("mios.toml"), text).unwrap();
        root
    };
    let planned = "planned_actions = []";
    let good = with(planned, planned);
    let json = |args: &[&str]| -> Value {
        let (code, out, err) = inputd(good.path(), args);
        assert_eq!(code, 0, "{args:?}: {err}");
        serde_json::from_str(&out).unwrap()
    };

    let settings: toml::Value = shipped.parse().unwrap();
    let global = &settings["keybindings"]["global"];
    let checked = json(&["check"]);
    assert_eq!(checked["valid"], true);
    assert_eq!(checked["unresolved_actions"], serde_json::json!([]));
    assert_eq!(
        checked["exclusive_grab"].as_bool(),
        global["controller"]["exclusive_grab"].as_bool()
    );
    assert!(checked["bindings"].as_u64() >= Some(1));

    let resolved = json(&["resolve-action", "mios:test-true"]);
    assert_eq!(resolved["argv"], serde_json::json!(["/bin/true"]));
    assert_eq!(resolved["executed"], false);

    let vm = &json(&["map"])["global"]["vm"];
    assert!(vm["looking_glass_classes"]
        .as_array()
        .unwrap()
        .contains(&"looking-glass-client".into()));
    assert_eq!(vm["x11_rdp_escape_key"], "Control_R");
    assert_eq!(vm["looking_glass_escape_key"], "Scroll_Lock");

    // Right Ctrl is the VM's host key, so it must stay apart from Ctrl.
    for (args, code, out, err) in [
        (&["dispatch", "mios:test-true"][..], 0, "", ""),
        (&["dispatch", "mios:test-three"], 3, "", ""),
        (
            &["dispatch", "mios:not-configured"],
            1,
            "",
            "no installed dispatcher: not-configured",
        ),
        (
            &["resolve-action", "mios:not-configured"],
            1,
            "",
            "no installed dispatcher: not-configured",
        ),
        (
            &["normalize", "RIGHTCTRL+Space"],
            0,
            "RIGHTCTRL+space\n",
            "",
        ),
        (&["normalize", "CTRL+Space"], 0, "CTRL+space\n", ""),
        (&["normalize", "super+ctrl+p"], 0, "SUPER+CTRL+p\n", ""),
        (&["normalize", "SUPER+"], 1, "", "invalid chord step SUPER+"),
        (
            &["vm-action", "toggle_vm_passthrough"],
            1,
            "",
            "compositor signature missing",
        ),
    ] {
        let got = inputd(good.path(), args);
        assert_eq!((got.0, &*got.1), (code, out), "{args:?}: {}", got.2);
        assert!(got.2.contains(err), "{args:?}: {}", got.2);
    }

    let both = with(planned, "planned_actions = [\"mios:test-true\"]");
    let (code, _, err) = inputd(both.path(), &["check"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("both implemented and planned: mios:test-true"),
        "{err}"
    );
}
