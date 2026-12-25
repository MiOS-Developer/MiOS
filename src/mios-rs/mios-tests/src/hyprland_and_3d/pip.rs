// AI-hint: Tests of the picture-in-picture daemon's settings check and of the nested-session launcher's plans, run on changed copies of the shipped settings.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tools/native/mios-pip-gravity/src/main.rs, tools/native/mios-gen/src/nested_session.rs, usr/share/mios/mios.toml, tests/test-pip-behaviours-live.py, tests/test-nested-multiuse-live.py
use crate::support::*;
use serde_json::{json, Value};
use std::{error::Error, fs, path::Path};

type Change<'a> = (&'a str, &'a str);

/// The program on the shipped settings alone, each dotted key set to a TOML value ("" removes it).
fn on(dir: &Path, program: &str, changes: &[Change]) -> Run {
    let mut all = settings().clone();
    for (path, value) in changes {
        let (tables, key) = path.rsplit_once('.').unwrap();
        let mut table = &mut all;
        for name in tables.split('.') {
            table = table[name].as_table_mut().unwrap();
        }
        if value.is_empty() {
            assert!(table.remove(key).is_some(), "mios.toml has no {path}");
        } else {
            let mut new: toml::Table = format!("new = {value}").parse().unwrap();
            table.insert(key.into(), new.remove("new").unwrap());
        }
    }
    write(&dir.join("mios.toml"), &all.to_string());
    let mut run = native(program)
        .env("MIOS_VENDOR_TOML", dir.join("mios.toml"))
        .env("MIOS_VENDOR_TOML_D", repo().join("usr/lib/mios/mios.d"))
        .env("XDG_RUNTIME_DIR", dir);
    for layer in ["HOST_TOML", "HOST_TOML_D", "USER_TOML", "USER_TOML_D"] {
        run = run.env(&format!("MIOS_{layer}"), dir.join("absent"));
    }
    run
}

fn check(changes: &[Change]) -> Result<Done, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    on(dir.path(), "mios-pip-gravity", changes)
        .args(["check"])
        .done()
}

const FLICK: Change = ("desktop.pip_gravity.mass_model", "'flick'");
const SEAT: Change = (
    "desktop.nested.seats.p2",
    "{ user = 'Player Two', target = 'output', output = 'HDMI-A-1' }",
);

pub const CASES: &[Case] = &[
    (
        "no PiP or nested window takes the focus, at any resolution",
        || {
            let rules = setting(&["desktop", "hyprland", "window_rules"]);
            let rules = rules.as_array().unwrap();
            let lua = text("usr/share/mios/hyprland/hyprland.lua");
            let (first, asks) = ("no_initial_focus", "focus_on_activate");
            let nested: &[_] = &[(first, Some(true)), (asks, Some(false)), ("no_focus", None)];
            let browser: &[_] = &[(first, Some(true)), ("no_focus", Some(true))];
            for (name, flags) in [
                ("mios-nested-desktop", nested),
                ("mios-managed-pip-aspect", &nested[..1]),
                ("mios-browser-pip", browser),
                ("mios-chromium-pip", browser),
            ] {
                let mut named = rules.iter().filter(|r| r["name"].as_str() == Some(name));
                let rule = named.next().ok_or(name)?;
                let start = format!("hl.window_rule({{[\"name\"] = \"{name}\",");
                let shown = lua.lines().find(|l| l.starts_with(&start)).ok_or(name)?;
                for (flag, want) in flags {
                    let got = rule.get(flag).and_then(toml::Value::as_bool);
                    assert_eq!(got, *want, "{name} {flag}");
                    match want {
                        Some(on) => has(shown, &[&format!("[\"{flag}\"] = {on}")])?,
                        None => lacks(shown, &[&format!("[\"{flag}\"]")])?,
                    }
                }
                if flags == browser {
                    for (key, parts) in [("size", "monitor_w*"), ("move", "monitor_h*")] {
                        let value = rule[key].as_str().unwrap();
                        has(value, &[parts])?;
                        has(shown, &[value])?;
                        assert!(
                            value.split(' ').all(|v| v.starts_with("monitor_")),
                            "{value}"
                        );
                    }
                }
            }
            // A second system monitor window once came up with every nested session.
            lacks(lua, &["mios mon"])?;
            lacks(
                text("tools/native/mios-gen/src/nested_session.rs"),
                &["MiOS System Monitor"],
            )
        },
    ),
    (
        "the PiP check reports the shipped and the older settings",
        || {
            assert_eq!(
                setting(&["desktop", "pip_gravity", "stack_gap"]).as_str(),
                Some("theme.shell.edge_margin_px")
            );
            let keys = [
                "resize_snap_proximity_px",
                "rail_swap_px",
                "rail_swap_travel_frac",
                "mass_model",
            ];
            let paths = keys.map(|key| format!("desktop.pip_gravity.{key}"));
            let older = paths.each_ref().map(|path| (path.as_str(), ""));
            for (changes, report, missing) in [
                (
                    &[][..],
                    "resize_snap=32 rail_swap=120 mass_model=inertia",
                    &[][..],
                ),
                (&[FLICK], "mass_model=flick", &[]),
                (
                    &older,
                    "resize_snap=0 rail_swap=0 mass_model=inertia",
                    &keys,
                ),
            ] {
                let done = check(changes)?;
                assert_eq!(done.code, 0, "{}", done.err);
                has(&done.out, &["ok enabled=", report])?;
                has(&done.err, missing)?;
                assert_eq!(done.err.contains("lacks"), !missing.is_empty());
            }
            Ok(())
        },
    ),
    ("the PiP check refuses broken settings by name", || {
        for (changes, why) in [
            (
                &[("desktop.pip_gravity.mass_model", "'heavy'")][..],
                "mass_model",
            ),
            (
                &[("desktop.pip_gravity.resize_snap_proximity_px", "-1")],
                "resize_snap_proximity_px",
            ),
            (
                &[("desktop.pip_gravity.rail_swap_travel_frac", "0")],
                "rail_swap_travel_frac",
            ),
            (
                &[("desktop.pip_gravity.flick.pull", "[-1.0, 0.04]")],
                "flick",
            ),
            (&[FLICK, ("desktop.pip_gravity.flick", "")], "flick"),
            (&[("desktop.pip_gravity", "")], "pip_gravity"),
        ] {
            let done = check(changes)?;
            assert_eq!(done.code, 2, "{changes:?}: {}", done.out);
            has(&done.err, &[why])?;
        }
        Ok(())
    }),
    (
        "nested-session flags win over the seat, the seat over the defaults",
        || {
            let dir = tempfile::tempdir()?;
            for (args, want) in [
                ("", json!(["pip", "", "", "mios-nested", "fit"])),
                (
                    "--seat p2",
                    json!([
                        "output",
                        "HDMI-A-1",
                        "Player Two",
                        "mios-nested-p2",
                        "native"
                    ]),
                ),
                (
                    "--seat p2 --target hypr3d --user Guest",
                    json!(["hypr3d", "", "Guest", "mios-nested-p2", "fit"]),
                ),
                (
                    "--layout window",
                    json!(["window", "", "", "mios-nested", "fit"]),
                ),
            ] {
                let out = on(dir.path(), "mios-gen", &[SEAT])
                    .args(["nested-session", "--plan"])
                    .args(args.split_whitespace())
                    .ok()?;
                let plan: Value = serde_json::from_str(&out)?;
                let got = ["target", "output", "user", "tmux_socket_name", "scale_mode"]
                    .map(|key| plan[key].as_str().unwrap_or_default());
                assert_eq!(json!(got), want, "{args}");
                assert_eq!(plan["devices"], json!([]), "{args}");
            }
            for (args, mode) in [("--target remote", "native"), ("--target pip", "fit")] {
                let config = on(dir.path(), "mios-gen", &[])
                    .args(["nested-session", "--dry-run"])
                    .args(args.split_whitespace())
                    .ok()?;
                has(&config, &[&format!("local nested_fit={{mode='{mode}'")])?;
            }
            Ok(())
        },
    ),
    (
        "a nested session that cannot start is refused and leaves nothing",
        || {
            let dir = tempfile::tempdir()?;
            let device = "desktop.nested.devices.default";
            let missing = [
                (device, "['name:MiOS Missing Fixture Device']"),
                ("system.memory_admission.min_available_mb", "0"),
            ];
            for (args, code, why) in [
                ("--plan", 1, "no input device is named"),
                ("--plan --no-devices", 0, r#""devices":[]"#),
                ("--plan --no-devices --target output", 1, "needs an output"),
                (
                    "--plan --device /dev/input/event999999999",
                    1,
                    "event999999999",
                ),
                ("--plan --device /dev/null", 1, "expected a"),
                ("--plan --no-devices --target tv", 2, "tv"),
                (
                    "--no-devices --target window",
                    1,
                    "parent Wayland display missing",
                ),
                (
                    "--no-devices --target output --output DP-1",
                    1,
                    "requires a parent Hyprland compositor",
                ),
            ] {
                let done = on(dir.path(), "mios-gen", &missing)
                    .args(["nested-session"])
                    .args(args.split_whitespace())
                    .done()?;
                let all = done.out + &done.err;
                assert_eq!(done.code, code, "{args}: {all}");
                has(&all, &[why]).map_err(|e| format!("{args}: {e}\n{all}"))?;
            }
            let left: Vec<_> = fs::read_dir(dir.path().join("mios/nested-sessions"))
                .into_iter()
                .flatten()
                .chain(fs::read_dir(dir.path())?)
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.starts_with("mios-nested-desktop-") || name.ends_with(".json"))
                .collect();
            assert!(left.is_empty(), "{left:?}");
            Ok(())
        },
    ),
];
