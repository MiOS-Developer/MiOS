// AI-hint: Tests of the global key bindings, the Super+Escape overlay, the second login session, window shadows, the touch-sized window controls, file dialogs and one wallpaper per screen.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-gate/src/keybinds.rs, usr/libexec/mios/mios-sync-theme, usr/share/mios/hyprland/patches/hyprbars-overlay.patch, etc/xdg/xdg-desktop-portal/portals.conf, usr/share/mios/wallpaper/Host.qml
use super::{found, live::Fallible};
use crate::support::*;
use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::Path, path::PathBuf};

const TOML: &str = "usr/share/mios/mios.toml";
const LUA: &str = "usr/share/mios/hyprland/hyprland.lua";

/// The text with every match of the pattern changed; there must be one.
fn change(text: &str, pattern: &str, to: &str) -> String {
    let pattern = Regex::new(pattern).unwrap();
    assert!(pattern.is_match(text), "nothing to change: {pattern}");
    pattern.replace_all(text, to).into_owned()
}
/// A program in `dir` that runs the one of this name from this checkout.
fn forward(dir: &Path, loader: &str, name: &str) -> PathBuf {
    let loader = repo().join("tools/lib").join(loader);
    let script = format!(
        "#!/bin/sh\nexec bash '{}' {name} \"$@\"\n",
        loader.display()
    );
    stand_in(dir, name, &script)
}

/// GNOME's default shortcuts that a Hyprland chord can meet, as [`chord`] writes them.
const GNOME: &str =
    "SUPER+space SUPER+v SUPER+p SUPER+escape SUPER+left SUPER+right SUPER+up SUPER+down \
    SUPER+1 SUPER+2 SUPER+3 SUPER+4 SUPER+5 SUPER+6 SUPER+7 SUPER+8 SUPER+9 SUPER+super_l print";

fn chord(raw: &str) -> String {
    let mut parts: Vec<&str> = raw.split('+').map(str::trim).collect();
    let key = parts.pop().unwrap().to_lowercase();
    let mut parts: Vec<String> = parts.iter().map(|part| part.to_uppercase()).collect();
    parts.sort();
    parts.push(key);
    parts.join("+")
}

/// The Hyprland chords that GNOME also uses and that no row of `collisions` settles.
fn unsettled(lua: &str, collisions: &[toml::Value]) -> Vec<String> {
    let mut settled = BTreeSet::new();
    for row in collisions {
        let text = |key: &str| row[key].as_str().unwrap().trim();
        if text("gnome_default").is_empty() || text("resolution").is_empty() {
            continue;
        }
        match text("chord").strip_suffix("1..9") {
            Some(mods) => settled.extend((1..10).map(|n| chord(&format!("{mods}{n}")))),
            None => drop(settled.insert(chord(text("chord")))),
        }
    }
    let binds = Regex::new(r#"hl\.bind\("([^"]+)""#).unwrap();
    let mut open: Vec<_> = binds.captures_iter(lua).map(|c| chord(&c[1])).collect();
    open.retain(|c| GNOME.split_whitespace().any(|g| g == c) && !settled.contains(c));
    open
}

/// Runs mios-sync-theme for this user file with this generator; the overlay's rows as "KEYS label | keyboard |
/// mouse | touch | touchpad | controller | console".
fn overlay(
    dir: &Path,
    user: &str,
    generator: Option<&Path>,
    uid: Option<&str>,
) -> Fallible<Vec<String>> {
    write(&dir.join("user.toml"), user);
    let mut script = match uid {
        Some(uid) => run("unshare").args(["--user", &format!("--map-user={uid}"), "bash"]),
        None => run("bash"),
    }
    .args(["usr/libexec/mios/mios-sync-theme", "--bridge-only"])
    .env("MIOS_VENDOR_TOML", repo().join(TOML))
    .env("MIOS_HOST_TOML", dir.join("none.toml"))
    .env("MIOS_USER_TOML", dir.join("user.toml"))
    .env(
        "MIOS_DOTFILES_RENDER",
        forward(dir, "miosd.sh", "mios-dotfiles-render"),
    )
    .env("MIOS_THEME_OUT_DIR", dir.join("out"));
    if let Some(generator) = generator {
        script = script.env("MIOS_GEN", generator);
    }
    script.ok()?;
    let theme = fs::read_to_string(dir.join("out/theme.json"))?;
    let theme: Value = serde_json::from_str(&theme)?;
    let rows = theme["keymap"].as_array().ok_or("no keymap")?.iter();
    let word = |row: &Value, key: &str| row[key].as_str().unwrap().to_owned();
    let devices = "keyboard mouse touch touchpad controller console";
    let line = |row: &Value| {
        let columns = devices.split(' ').map(|device| word(row, device));
        let columns: String = columns.map(|column| format!(" | {column}")).collect();
        word(row, "keys").replace(' ', "") + " " + &word(row, "label") + &columns
    };
    Ok(rows.map(line).collect())
}

/// What stops a wallpaper host from putting exactly one window on each screen.
fn wallpaper_faults(qml: &str) -> Vec<&'static str> {
    let rules = [
        (
            true,
            r"(?s)Instantiator.*Qt\.application\.screens",
            "one window per screen",
        ),
        // Qt picks a shown window's screen from its position, and (0,0) is always the first one.
        (true, r"(?m)^\s*x:\s*modelData\.virtualX\s*$", "x"),
        (true, r"(?m)^\s*y:\s*modelData\.virtualY\s*$", "y"),
        (
            true,
            r"(?m)^\s*visible:\s*false\s*$",
            "shown before it has a screen",
        ),
        (
            true,
            r"LayerShell\.Window\.wantsToBeOnActiveScreen:\s*false",
            "follows the focus",
        ),
        // It takes a QScreen, which QML does not have, and stays null.
        (false, r"(?m)^\s*LayerShell\.Window\.screen\s*:", "screen"),
        (
            false,
            r"(?m)^\s*LayerShell\.Window\.screenConfiguration\s*:",
            "screenConfiguration",
        ),
    ];
    let broken = rules
        .iter()
        .filter(|(want, rule, _)| Regex::new(rule).unwrap().is_match(qml) != *want);
    broken.map(|rule| rule.2).collect()
}

/// The text with this exact part changed; it must be there.
fn swap(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "nothing to change: {from}");
    text.replace(from, to)
}

pub const CASES: &[Case] = &[
    (
        "a changed mode, scale or turn keeps the monitor's colour profile",
        || {
            let Some(lua) = ["lua", "luajit"].into_iter().find(|p| installed(p)) else {
                return skip("lua is not installed");
            };
            let source = text("tools/native/mios-gen/src/render.rs");
            let start = "const MONITOR_PROFILE_HELPERS: &str = r#\"";
            let helpers = source.split_once(start).ok_or("no helpers")?.1;
            let helpers = helpers.split_once("\"#;").unwrap().0;
            let fixture = "src/mios-rs/mios-tests/fixtures/hyprland_and_3d/monitor_geometry.lua";
            let check = |helpers: &str| run(lua).args([fixture]).input(helpers);
            check(helpers).ok()?;
            for (from, to) in [
                (
                    "mios_monitor_profiles[change.output] or mios_monitor_base",
                    "mios_monitor_base",
                ),
                ("transform=true}", "transform=true, cm=true}"),
                (
                    " mios_monitor_profiles[change.output] = mios_copy_monitor_spec(merged)\n",
                    "",
                ),
            ] {
                check(&swap(helpers, from, to)).refused("assertion failed")?;
            }
            // A rule the compositor refused must not be remembered.
            let kept = " mios_monitor_profiles[change.output] = mios_copy_monitor_spec(merged)\n";
            let early = swap(helpers, kept, "");
            let call = " local result = hl.monitor(merged)\n";
            let early = swap(&early, call, &format!("{kept}{call}"));
            check(&early).refused("assertion failed").map(|_| ())
        },
    ),
    ("the key binding check refuses broken files", || {
        let gate = |root: &Path| {
            native("mios-gate")
                .args(["keybind-collisions", "--root"])
                .args([root])
        };
        let clean = gate(repo()).ok()?;
        has(&clean, &["0 finding(s)"])?;
        lacks(&clean, &[" 0 declared binding(s)"])?;
        let no_drawer = change(text(LUA), r"(?m)^.*hl\.bind\(.*drawer toggle.*\n", "");
        let realizer = r#"("mios:vm-command-modifier"\s*=\s*)"hyprland""#;
        let realizer = change(text(TOML), realizer, "${1}\"shell\"");
        let closes = "\nhl.bind(\"SUPER + F11\", hl.dsp.window.close())\n";
        for (path, content, why) in [
            (
                LUA,
                Some(no_drawer),
                "app-drawer: realized_by hyprland but no compositor binding",
            ),
            (
                TOML,
                Some(realizer),
                "native action realizer: mios:vm-command-modifier",
            ),
            (
                LUA,
                Some(text(LUA).to_owned() + closes),
                "collision chord SUPER+f11",
            ),
            (LUA, None, "required compositor projection"),
            (TOML, None, "missing"),
        ] {
            let broken = tree(&[TOML, LUA]);
            match content {
                Some(content) => write(&broken.path().join(path), &content),
                None => fs::remove_file(broken.path().join(path))?,
            }
            gate(broken.path()).refused(why)?;
        }
        Ok(())
    }),
    ("global keys keep their levels and controller layer", || {
        let global = setting(&["keybindings", "global"]);
        let list = |key: &str| global[key].as_array().unwrap();
        assert!(global["bypass_mod"].as_str().unwrap().starts_with("SUPER"));
        for name in ["hypr", "exec", "quickshell", "mios", "tmux", "readline"] {
            assert!(list("action_namespaces").contains(&name.into()), "{name}");
        }
        assert!(list("reserved_terminal").len() >= 5);
        for tier in 1..=3 {
            let mut bindings = list("bindings").iter();
            assert!(
                bindings.any(|b| b["tier"].as_integer() == Some(tier)),
                "{tier}"
            );
        }
        // What a click, a touch or a touchpad gesture does; every other row says "none".
        let on = |row: &toml::Value| {
            let of = |device: &str| {
                let bound = &row[device];
                bound
                    .get("chord")
                    .unwrap_or(bound)
                    .as_str()
                    .unwrap()
                    .to_owned()
            };
            let bound = ["mouse", "touch", "touchpad"].map(of);
            let shown = format!("{}: {}", row["id"].as_str().unwrap(), bound.join(" "));
            bound.iter().any(|chord| chord != "none").then_some(shown)
        };
        let host = |row: &&toml::Value| row.get("scope").and_then(|s| s.as_str()) != Some("app");
        let mut bound: Vec<_> = list("bindings")
            .iter()
            .filter(host)
            .filter_map(on)
            .collect();
        bound.sort();
        assert_eq!(
            bound,
            [
                "app-drawer: SUPER+mouse:274 touch:edge:bottom:up touchpad:swipe:4:up",
                "hypr3d-toggle: SUPER+SHIFT+mouse:274 none touchpad:swipe:4:down",
                "session-scale-down: SUPER+CTRL+mouse_down none none",
                "session-scale-up: SUPER+CTRL+mouse_up none none",
                "workspace-next: none none touchpad:swipe:3:right",
                "workspace-prev: none none touchpad:swipe:3:left",
            ]
        );
        let pad = &global["controller"];
        assert!(pad["system_layer"].get("BTN_TL").is_some() && pad["exclusive_grab"].is_bool());
        assert!(
            pad.get("recovery_argv").is_none(),
            "nothing recovers a grab any more: serve exits or idles"
        );
        // The gate and the input daemon both read these samples: good chords, refused ones and controller buttons.
        let samples: Value =
            serde_json::from_str(text("usr/share/mios/keybinds/chord-vectors.json"))?;
        let samples = samples["cases"].as_array().unwrap();
        assert!(samples.len() >= 12);
        let good = |sample: &Value| sample.get("expect").is_some();
        let button = |sample: &Value| sample["input"].as_str().unwrap().starts_with("BTN_");
        assert!(samples.iter().any(|sample| !good(sample)));
        assert!(samples.iter().any(|sample| button(sample) && good(sample)));
        Ok(())
    }),
    ("the input service ignores a row's device columns", || {
        let check = |settings: &str| {
            let root = tempfile::tempdir().unwrap();
            write(&root.path().join(TOML), settings);
            let tool = native("mios-inputd").args(["--root"]).args([root.path()]);
            tool.args(["check"]).done().unwrap()
        };
        let shipped = check(text(TOML));
        assert_eq!(shipped.code, 0, "{}", shipped.err);
        let told: Value = serde_json::from_str(&shipped.out)?;
        let rows = setting(&["keybindings", "global", "bindings"])
            .as_array()
            .unwrap();
        assert_eq!(told["valid"], true);
        assert_eq!(told["bindings"], rows.len());
        assert_eq!(told["unresolved_actions"], serde_json::json!([]));
        // It reads `chord` and the controller tables; other columns on the Dock's row leave its report as it was.
        let head = "[[keybindings.global.bindings]]\nid = \"app-drawer\"\n";
        let (before, rest) = text(TOML).split_once(head).ok_or("no Dock row")?;
        let (mut row, after) = match rest.split_once("\n[[") {
            Some((row, after)) => (row.to_owned(), after),
            None => return Err("the Dock row is the last one".into()),
        };
        for (column, to) in [
            ("mouse", "{ chord = \"SUPER+mouse:275\", bypass = \"SUPER+CTRL+mouse:275\", passthrough = [\"vm-passthrough\"] }"),
            ("touch", "\"none\""),
            ("touchpad", "{ chord = \"touchpad:swipe:5:up\", contexts = [\"desktop-2d\"] }"),
            ("controller", "[\"guide:tap\", \"BTN_SELECT:hold\"]"),
            ("console", "\"none\""),
        ] {
            let changed = change(&row, &format!("(?m)^{column} = .*$"), &format!("{column} = {to}"));
            assert_ne!(changed, row, "{column}");
            row = changed;
        }
        let bound = check(&format!("{before}{head}{row}\n[[{after}"));
        assert_eq!((bound.code, &bound.out), (0, &shipped.out), "{}", bound.err);
        // In a controller table a device column would be a setting nobody reads.
        for table in ["osk", "agent_pad", "teleport"] {
            let header = format!("[keybindings.global.controller.{table}]\n");
            assert_eq!(text(TOML).matches(&header).count(), 1, "{table}");
            for column in ["mouse = \"none\"", "touchpad = \"touchpad:swipe:4:up\""] {
                let planted = text(TOML).replace(&header, &format!("{header}{column}\n"));
                let told = check(&planted);
                assert_ne!(told.code, 0, "{column} in {table}");
                has(
                    &(told.out + &told.err),
                    &[column.split(' ').next().unwrap()],
                )?;
            }
        }
        Ok(())
    }),
    ("the Super+Escape overlay follows the user's keys", || {
        let dir = tempfile::tempdir()?;
        let refuses = "#!/bin/sh\necho unknown subcommand >&2\nexit 2\n";
        let old = stand_in(dir.path(), "old-gen", refuses);
        assert!(overlay(dir.path(), "", Some(&old), None)?.is_empty());
        let gen = forward(dir.path(), "native.sh", "mios-gen");
        let user =
            "[desktop.hyprland.hypr3d.controller]\ntoggle_chord = [\"BTN_TL\", \"BTN_TR\"]\n";
        let tap = "[keybindings.global.controller]\nglobal_capture_toggle = false\n";
        for (user, shown, gone) in [
            ("", "PadL3+R3 Attach/detach", "PadLB+RB "),
            (user, "PadLB+RB ", "PadL3+R3 "),
            (tap, "PadL3+R3 Hypr3D room (tap)", "PadL3+R3 Attach"),
        ] {
            let rows = overlay(dir.path(), user, Some(&gen), None)?;
            let starts = |keys: &str| rows.iter().any(|row| row.starts_with(keys));
            assert!(starts(shown) && !starts(gone), "{rows:?}");
            assert!(starts("PadSelect+Start Zoom focused"), "{rows:?}");
            let over = rows.iter().any(|row| row.contains("over captured"));
            assert!(over, "{rows:?}");
            // Every row names every device; "none" where the action has no binding there.
            assert!(
                rows.iter()
                    .all(|row| !(row.clone() + " |").contains("|  |")),
                "{rows:?}"
            );
            for line in [
                "SUPER+Space App drawer | SUPER + Space | SUPER + mouse:274 | touch:edge:bottom:up | touchpad:swipe:4:up | Guide tap | tmux M-Space, native tmux:menu",
                "PadGuide+East Close window | none | none | none | none | Guide + East | none",
            ] {
                assert!(rows.iter().any(|row| row == line), "{line}: {rows:#?}");
            }
        }
        Ok(())
    }),
    ("a user's overlay generator never runs for root", || {
        let root = run("id").args(["-u"]).ok()?.trim() == "0";
        // The caller's own side first: it needs no user namespace.
        for runs in [!root, root] {
            let uid = if runs { "1000" } else { "0" };
            let map = format!("--map-user={uid}");
            let mapped = run("unshare").args(["--user", &map, "true"]).done();
            let mapped = mapped.is_ok_and(|done| done.code == 0);
            if !mapped && runs == root {
                return skip("no user namespaces here");
            }
            let dir = tempfile::tempdir()?;
            let ran = dir.path().join("ran");
            let gen = format!("#!/bin/sh\ntouch '{}'\necho '[]'\n", ran.display());
            let gen = stand_in(dir.path(), "gen", &gen);
            let user = format!("[desktop.controls]\nmios_gen = \"{}\"\n", gen.display());
            overlay(dir.path(), &user, None, mapped.then_some(uid))?;
            assert_eq!(ran.exists(), runs, "uid {uid}, mapped: {mapped}");
        }
        Ok(())
    }),
    ("both sessions are offered, their shortcuts settled", || {
        let both = setting(&["desktop", "second_session"]);
        let list = |key: &str| both[key].as_array().unwrap().as_slice();
        assert!(!list("hyprland_sessions").is_empty() && !list("keymap_tables").is_empty());
        for id in list("hyprland_sessions") {
            let id = id.as_str().unwrap();
            text(&format!("usr/share/wayland-sessions/{id}.desktop"));
        }
        for table in list("keymap_tables") {
            let path: Vec<&str> = table.as_str().unwrap().split('.').collect();
            assert!(!setting(&path).as_array().unwrap().is_empty(), "{table}");
        }
        assert_eq!(both["gnome_session"].as_str(), Some("gnome"));
        let dirs = setting(&["desktop", "greeter", "session_dirs"]);
        let dirs = dirs.as_array().unwrap();
        assert!(dirs.contains(&"/usr/share/wayland-sessions".into()));
        let packages = setting(&["packages"]).as_table().unwrap().values();
        let mut packages = packages.filter_map(|p| p.get("pkgs")?.as_array()).flatten();
        assert!(packages.any(|p| p.as_str() == Some("gnome-session-wayland-session")));

        let rows = list("collisions");
        assert_eq!(unsettled(text(LUA), rows), [""; 0]);
        let without = |chord: &str| -> Vec<_> {
            let others = rows.iter().filter(|r| r["chord"].as_str() != Some(chord));
            others.cloned().collect()
        };
        assert_eq!(unsettled(text(LUA), &without("SUPER+V")), ["SUPER+v"]);
        assert!(unsettled("hl.bind(\"SUPER + 2\", x)", &without("SUPER+1..9")) == ["SUPER+2"]);
        let mut silent = rows.to_vec();
        silent[0]["resolution"] = " ".into();
        assert_eq!(unsettled(text(LUA), &silent), ["SUPER+space"]);
        Ok(())
    }),
    ("window manager colours come from the settings", || {
        let render = |settings: &str| {
            let dir = tempfile::tempdir().unwrap();
            write(&dir.path().join("mios.toml"), settings);
            let done = miosd("wm_config_gen.py")
                .args(["--wm", "hyprland", "--out-dir"])
                .args([dir.path()])
                .env("MIOS_VENDOR_TOML", dir.path().join("mios.toml"))
                .done()
                .unwrap();
            let conf = fs::read_to_string(dir.path().join("hyprland/hyprland.conf"));
            (done, conf.unwrap_or_default())
        };
        let colours = |conf: &str| found(r"(?:rgba\(|#)([0-9A-Fa-f]{6})", conf);
        let alpha = r#"alpha_active = "99""#;
        let (done, conf) = render(text(TOML));
        assert_eq!(done.code, 0, "{}", done.err);
        has(
            &conf,
            &[
                "col.shadow = rgba(0A0A0A99)",
                "col.shadow_inactive = rgba(0A0A0A44)",
            ],
        )?;
        assert!(colours(&conf).len() > 1);
        let one = change(text(TOML), r##""#[0-9A-Fa-f]{6}""##, "\"#123456\"");
        let (_, conf) = render(&change(&one, alpha, "alpha_active = \"7F\""));
        has(
            &conf,
            &[
                "col.shadow = rgba(1234567F)",
                "col.shadow_inactive = rgba(12345644)",
            ],
        )?;
        assert_eq!(colours(&conf), ["123456".to_owned()].into());
        for (from, to, key) in [
            (r##"rgb = "#0A0A0A""##, "rgb = \"not-a-colour\"", "rgb"),
            (alpha, "alpha_active = \"9\"", "alpha_active"),
        ] {
            let (done, conf) = render(&change(text(TOML), from, to));
            assert_eq!((done.code, conf.as_str()), (1, ""), "{key}");
            let named = format!("[desktop.hyprland.shadow_tint].{key}");
            has(&done.err, &[&named])?;
        }
        // Hyprland gets the config table whole and refuses keys it does not know.
        let shadow = setting(&["desktop", "hyprland", "config", "decoration", "shadow"]);
        let tint = setting(&["desktop", "hyprland", "shadow_tint"]);
        let tint = tint.as_table().unwrap();
        assert!(tint.len() == 3 && tint.keys().all(|key| shadow.get(key).is_none()));
        Ok(())
    }),
    ("the title bar plugin has the configured controls", || {
        let patch = text("usr/share/mios/hyprland/patches/hyprbars-overlay.patch").lines();
        let added = patch.filter(|l| l.starts_with('+') && !l.starts_with("+++"));
        let added = added.map(|l| &l[1..]).collect::<Vec<_>>().join("\n");
        let set = found(r#"\["(mobile_\w+)"\] = "#, text(LUA));
        for key in ["mobile_touch_target", "mobile_menu_action"] {
            assert!(set.contains(key), "{set:?}");
        }
        assert!(Regex::new(r#"\["mobile_menu_icon"\] = "[^"]"#)?.is_match(text(LUA)));
        for key in &set {
            has(&added, &[&format!("\"plugin:hyprbars:{key}\"")])?;
        }
        has(text(LUA), &["[\"hyprbars:mobile\"] = true"])?;
        has(&added, &[
            "registerEffect(\"hyprbars:mobile\")",
            // Each tab is at least a finger wide and high, and all of it takes the tap.
            "std::max(H, (double)std::max<Config::INTEGER>(0, g_pGlobalState->config.mobileTouchTarget->value()))",
            "std::max((double)g_pGlobalState->config.mobileTouchTarget->value(), mobileButtonSize() + 2.0 * PAD)",
            "const double H  = tabHeight();",
            "coords.x >= TABS[1].x && coords.x <= TABS[1].x + TABS[1].w",
            "drawTab(STRIP.x + TABS[i].x, TABS[i].w, texBox)",
        ])?;
        for (what, rule) in [
            (
                "always raised",
                r"revealEnabled\(\) \{\n.*mobileMode\(\)\)\n\s+return false;",
            ),
            (
                "never makes way",
                r"if \(mobileMode\(\)\) \{\n\s+// mobile: the status pill",
            ),
        ] {
            assert!(Regex::new(rule)?.is_match(&added), "{what}");
        }
        Ok(())
    }),
    ("phone controls fit a finger and clear the pill", || {
        let find = |pattern: &str| -> f64 {
            let found = Regex::new(pattern).unwrap().captures(text(LUA));
            let found = found.unwrap_or_else(|| panic!("no {pattern}"));
            found[1].parse().unwrap()
        };
        let number = |key: &str| find(&format!(r#"\["{key}"\] = (\d+)"#));
        let button = find(r#"add_button\(\{.*?\["size"\] = (\d+)"#);
        let (rounding, pad) = (number("rounding"), number("pill_padding"));
        // A 440 px wide phone with a 92 px pill in the middle and 6 px beside the window.
        let faults = |touch: f64| {
            let wide = touch.max(button + 2.0 * pad);
            let high = touch.max(number("bar_height"));
            let fillet = rounding.min(high) / 2.0;
            let inset = rounding + fillet;
            let desktop = number("bar_padding") - pad;
            assert!(
                (inset - desktop).abs() <= 2.0,
                "not where the desktop tab sits"
            );
            let faults = [
                (wide.min(high) < 44.0, "small"),
                (wide > 88.0, "wide"),
                (6.0 + inset + wide + fillet > 174.0, "under the pill"),
            ];
            let faults = faults.into_iter().filter(|f| f.0);
            faults.map(|f| f.1).collect::<Vec<_>>()
        };
        assert_eq!(number("mobile_touch_target"), 44.0);
        assert_eq!(faults(44.0), [""; 0]);
        assert_eq!(faults(30.0), ["small"]);
        assert_eq!(faults(160.0), ["wide", "under the pill"]);
        Ok(())
    }),
    ("each desktop portal goes to its own program", || {
        let conf = text("etc/xdg/xdg-desktop-portal/portals.conf");
        let route = |portal: &str| {
            let key = format!("org.freedesktop.impl.portal.{portal}");
            unit_values(conf, "preferred", &key)
        };
        assert_eq!(
            unit_values(conf, "preferred", "default"),
            ["hyprland;gnome;gtk"]
        );
        for (portal, to) in [
            ("FileChooser", "gtk"),
            ("AppChooser", "gtk"),
            ("Secret", "gnome-keyring"),
        ] {
            assert_eq!(route(portal), [to], "{portal}");
        }
        for portal in ["ScreenCast", "Screenshot", "GlobalShortcuts"] {
            let own = route(portal);
            let ours = own.iter().all(|to| to.starts_with("hyprland"));
            assert!(ours, "{portal}: {own:?}");
        }
        Ok(())
    }),
    ("each screen gets its own wallpaper window", || {
        for host in ["Host", "WebHost"] {
            let qml = text(&format!("usr/share/mios/wallpaper/{host}.qml"));
            assert_eq!(wallpaper_faults(qml), [""; 0], "{host}");
        }
        let start = "Instantiator { model: Qt.application.screens\n delegate: Window {\n screen: modelData\n";
        let first = format!("{start} visible: true\n LayerShell.Window.screenConfiguration: LayerShell.Window.ScreenFromQWindow\n}}}}");
        assert_eq!(
            wallpaper_faults(&first),
            [
                "x",
                "y",
                "shown before it has a screen",
                "follows the focus",
                "screenConfiguration"
            ]
        );
        let second = format!("{start} visible: false\n LayerShell.Window.wantsToBeOnActiveScreen: false\n LayerShell.Window.screen: win.modelData\n}}}}");
        assert_eq!(wallpaper_faults(&second), ["x", "y", "screen"]);
        Ok(())
    }),
];
