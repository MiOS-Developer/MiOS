// AI-hint: Tests of desktop feedback, login and look: the tmux, GTK and Windows colours, the prompt, the diff auditor and the compositor bake.
// AI-related: src/mios-rs/mios-tests/src/support.rs, automation/65-bake-hyprland.sh, usr/share/mios/windows/mios-native-client-setup.ps1, tools/native/mios-service-core/src/tmux_theme.rs
use crate::support::*;
use std::{fs, path::Path};

const BAKE: &str = "automation/65-bake-hyprland.sh";
const NATIVE: &str = r#"bash "$REPO/tools/lib/native.sh" mios-unit-gen"#;

/// Lines of the bake script, run against this checkout instead of an image root.
fn bake(script: &str, dir: &Path) -> Run {
    let script = script.replace("/usr/libexec/mios/mios-unit-gen", NATIVE);
    run("bash")
        .args(["-euo", "pipefail", "-c", &script])
        .env("REPO", repo().canonicalize().unwrap())
        .dir(dir)
}

/// The text from `start` up to `end`.
fn between(whole: &'static str, start: &str, end: &str) -> &'static str {
    let from = whole.find(start).unwrap_or_else(|| panic!("no {start}"));
    let size = whole[from..]
        .find(end)
        .unwrap_or_else(|| panic!("no {end}"));
    &whole[from..from + size]
}

pub const CASES: &[Case] = &[
    (
        "the tmux theme and prompt follow the settings and refuse unknown ones",
        || {
            let dir = tempfile::tempdir()?;
            let (user, out) = (dir.path().join("user.toml"), dir.path().join("run"));
            let render = |settings: &str, remote: bool| {
                write(&user, settings);
                let render = native("mios-gen")
                    .args(["render-tmux-theme", "--root", ".", "--runtime"])
                    .args([&out])
                    .env("MIOS_HOST_TOML", dir.path().join("none.toml"))
                    .env("MIOS_USER_TOML", &user);
                match remote {
                    true => render.env("SSH_CONNECTION", "127.0.0.1 5000 127.0.0.1 22"),
                    false => render,
                }
            };
            let read = |name: &str| fs::read_to_string(out.join(name));
            let nerd = "[theme.font]\nfamily = \"Any Nerd Font\"\n";
            let pane = "set -g window-active-style \"bg=";
            let (bar, glyph) = ("set -g status-style \"bg=", "\u{e0b6}");
            // The login greeter chooses its own glyphs.
            let greeter = regex::Regex::new("(?m)^# mios-greeter.*$")?;
            for (settings, remote, wanted, unwanted) in [
            ("[theme.tmux]\npane_background = \"terminal\"", false, [pane, "default,"].concat(), "window-active-style \"bg=#"),
            ("[theme.tmux]\npane_background = \"theme\"", false, [pane, "#"].concat(), "window-active-style \"bg=default"),
            ("[theme]\nacrylic = true\nopacity = 50\n[theme.tmux]\nstatus_background = \"auto\"", false, [bar, "default,"].concat(), "status-style \"bg=#"),
            ("[theme]\nacrylic = false\n[theme.tmux]\nstatus_background = \"auto\"", false, [bar, "#"].concat(), "status-style \"bg=default"),
            ("[theme.tmux]\nstatus_background = \"terminal\"", false, [bar, "default,"].concat(), "status-style \"bg=#"),
            ("[theme.tmux]\nstatus_position = \"bottom\"\nstatus_interval_s = 7", false, "set -g status-interval 7\n".into(), "status-position top"),
            ("[theme.font]\nfamily = \"SSH Plain Mono\"", false, "# Minimal Status Line Formatting".into(), glyph),
            (&format!("{nerd}[theme.tmux]\nstyle = \"rounded\""), false, glyph.into(), "# Minimal Status Line Formatting"),
            (&format!("{nerd}[theme.tmux]\nstyle = \"powerline\""), false, setting(&["theme", "prompt", "powerline_right"]).as_str().unwrap().into(), "# Minimal Status Line Formatting"),
            (&format!("{nerd}[theme.tmux]\nremote_glyph_mode = \"auto\""), true, "# Minimal Status Line Formatting".into(), "# Rounded Glyph Formatting"),
            (&format!("{nerd}[theme.tmux]\nremote_glyph_mode = \"nerd\""), true, glyph.into(), "# Minimal Status Line Formatting"),
        ] {
            render(settings, remote).ok()?;
            let config = greeter.replace(&read("tmux.conf")?, "").into_owned();
            has(&config, &[&wanted]).and_then(|()| lacks(&config, &[unwanted])).map_err(|e| format!("{settings}: {e}"))?;
        }
            // An operator's own key reaches tmux; the same key twice is refused.
            let keys = |second: &str| {
                let mut actions = setting(&["keybindings", "actions"]).clone();
                actions[0]["key"] = "u".into();
                actions[1]["key"] = second.into();
                let keybindings = toml::Table::from_iter([("actions".into(), actions)]);
                let user = toml::Table::from_iter([("keybindings".into(), keybindings.into())]);
                format!("{user}\n[colors]\nbg = \"#123456\"")
            };
            render(&keys("a"), false).ok()?;
            has(
                &read("tmux.conf")?,
                &["\" u new-window -c", &[bar, "#123456"].concat()],
            )?;
            let before = [read("tmux.conf")?, read("mios.omp.json")?];
            for text in &before {
                has(text, &["#123456"])?;
            }
            render(&keys("u"), false).refused("duplicate or non-mobile key: u")?;
            for key in [
                "pane_background",
                "status_background",
                "glyph_mode",
                "style",
                "status_position",
            ] {
                render(&format!("[theme.tmux]\n{key} = \"nonsense\""), false)
                    .refused(&format!("[theme.tmux].{key} must be"))?;
            }
            assert_eq!(
                before,
                [read("tmux.conf")?, read("mios.omp.json")?],
                "a refused setting changed the live files"
            );
            Ok(())
        },
    ),
    (
        "one accent colour reaches the Windows, GTK 3 and GTK 4 themes",
        || {
            let dir = tempfile::tempdir()?;
            let (user, out) = (dir.path().join("user.toml"), dir.path().join("theme"));
            write(
                &user,
                "[colors]\naccent = \"#1A407E\"\nansi_4_blue = \"#1A407F\"\n",
            );
            for (option, target, wanted) in [
                // Windows stores blue, green, red; the window manager puts an opaque alpha in front.
                (
                    "--export-reg",
                    "windows",
                    &[
                        "\"ColorTable01\"=dword:007f401a\r\n",
                        "\"AccentColor\"=dword:ff7e401a\r\n",
                        "[HKEY_CURRENT_USER\\Console\\MiOS]\r\n",
                    ][..],
                ),
                (
                    "--export-gtk3",
                    "gtk3",
                    &[
                        "@define-color mios_accent #1A407E;",
                        "@define-color theme_bg_color",
                    ],
                ),
                (
                    "--export-gtk4",
                    "gtk4",
                    &["--mios-accent: #1A407E;", "--accent-color:"],
                ),
            ] {
                let sync = |more: &[&str]| {
                    let tool = miosd("theme_sync.py")
                        .args(["--target", target, "--json", option])
                        .args([&out])
                        .args(more);
                    let said = tool
                        .env("MIOS_TOML_ROOT", repo())
                        .env("MIOS_USER_TOML", &user)
                        .ok()?;
                    let said: serde_json::Value = serde_json::from_str(&said)?;
                    assert_eq!(
                        (&said["target"], &said["palette"]["accent"]),
                        (&target.into(), &"#1A407E".into())
                    );
                    Ok::<_, Box<dyn std::error::Error>>(())
                };
                sync(&["--mock"])?;
                assert!(!out.exists(), "a mock run wrote {option}");
                sync(&[])?;
                has(&fs::read_to_string(&out)?, wanted)?;
                fs::remove_file(&out)?;
            }
            Ok(())
        },
    ),
    (
        "the Windows terminal setup gets the local and the remote prompt",
        || {
            let setup = text("usr/share/mios/windows/mios-native-client-setup.ps1");
            let call = "'/usr/libexec/mios/ux/theme_sync.py', '--render-prompt')";
            has(
                setup,
                &[
                    call,
                    "(& wsl.exe @themeSync)",
                    "(& wsl.exe @themeSync --remote)",
                ],
            )?;
            let dir = tempfile::tempdir()?;
            let render = |glyphs: &str, more: &[&str]| {
                let user = dir.path().join("user.toml");
                write(
                    &user,
                    &format!("[theme.prompt]\nremote_glyph_mode = \"{glyphs}\""),
                );
                miosd("theme_sync.py")
                    .args(["--render-prompt"])
                    .args(more)
                    .env("MIOS_TOML_ROOT", repo())
                    .env("MIOS_USER_TOML", user)
                    .ok()
            };
            let (local, plain) = (render("nerd", &[])?, render("auto", &["--remote"])?);
            assert_eq!(render("nerd", &["--remote"])?, local);
            assert_ne!(plain, local);
            for prompt in [local, plain] {
                assert!(
                    prompt.is_ascii(),
                    "the Windows console would garble the prompt"
                );
                let prompt: serde_json::Value = serde_json::from_str(&prompt)?;
                assert!(prompt["blocks"]
                    .as_array()
                    .is_some_and(|blocks| !blocks.is_empty()));
            }
            Ok(())
        },
    ),
    ("the diff auditor stages exactly what was decided", || {
        let dir = tempfile::tempdir()?;
        let staged = dir.path().join("staged.json");
        let audit = |line: &str| {
            let tool = miosd("diff_auditor.py").args([
                "--mock",
                "--json",
                "--ledger",
                "/nonexistent/ledger.json",
                "--staged-out",
            ]);
            Ok::<serde_json::Value, Box<dyn std::error::Error>>(serde_json::from_str(
                &tool.args([&staged]).args(line.split(' ')).ok()?,
            )?)
        };
        assert_eq!(audit("--list")?["total"], 3);
        assert!(!staged.exists(), "listing staged something");
        let (skill, profile, pam) = (
            "var/lib/mios/ai/skills/custom-agent.md",
            "etc/mios/profile.toml",
            "etc/pam.d/system-auth",
        );
        for (line, approved, rejected, pending) in [
            ("--approve-safe", &[skill][..], &[][..], 2),
            (
                "--approve etc/mios/profile.toml --reject etc/pam.d/system-auth",
                &[profile],
                &[pam],
                1,
            ),
            ("--approve-all", &[profile, pam, skill], &[], 0),
        ] {
            let manifest = &audit(line)?["staged_manifest"];
            for (list, wanted) in [("approved_diffs", approved), ("rejected_diffs", rejected)] {
                let mut paths: Vec<_> = manifest[list]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|d| d["path"].as_str().unwrap())
                    .collect();
                paths.sort_unstable();
                assert_eq!(paths, wanted, "{line}: {list}");
            }
            assert_eq!(
                (&manifest["total_pending"], &manifest["bake_ready"]),
                (&pending.into(), &true.into()),
                "{line}"
            );
            assert!(staged.exists(), "{line}");
        }
        Ok(())
    }),
    (
        "the wallpaper unit starts the program the settings name",
        || {
            let unit = text("usr/lib/systemd/user/mios-wallpaper.service");
            let service = setting(&["user_units", "mios-wallpaper.service", "Service"]);
            let start = service["ExecStart"].as_str().unwrap();
            assert!(start.starts_with("/usr/bin/mios-wallpaperd "), "{start}");
            for (section, key, value) in [
                ("Service", "ExecStart", start),
                ("Service", "Restart", "on-failure"),
                ("Unit", "After", "graphical-session.target"),
                ("Install", "WantedBy", "mios-desktop.target"),
            ] {
                assert_eq!(unit_values(unit, section, key), [value]);
            }
            Ok(())
        },
    ),
    (
        "the compositor bake renders an operator's window gap",
        || {
            // It once checked the shipped files instead, so a tuned gap failed the build.
            let script = text(BAKE);
            let generators = between(script, "for _gen in", "done");
            has(generators, &["ux/wm_config_gen.py", "--write-fixture /\n"])?;
            lacks(script, &["--check-fixture"])?;
            let dir = tempfile::tempdir()?;
            let settings = dir.path().join("mios.toml");
            let gap = regex::Regex::new(r"(?m)^wm_gaps_outer_px\s*=\s*\d+")?;
            write(
                &settings,
                &gap.replace(text("usr/share/mios/mios.toml"), "wm_gaps_outer_px = 31"),
            );
            let render = miosd("wm_config_gen.py")
                .args(["--write-fixture"])
                .args([dir.path()]);
            render.env("MIOS_VENDOR_TOML", &settings).ok()?;
            for (file, line) in [
                ("hyprland/hyprland.conf", "gaps_out = 31\n"),
                ("sway/config", "gaps outer 31\n"),
            ] {
                has(
                    &fs::read_to_string(dir.path().join("usr/share/mios").join(file))?,
                    &[line],
                )?;
            }
            Ok(())
        },
    ),
    (
        "the compositor bake checks MiOS user units, not the distribution's",
        || {
            let script = text(BAKE);
            assert_eq!(
                script.matches("--user --check").count(),
                1,
                "one unit check, in the function"
            );
            has(
                script,
                &["\n_rpm_source_root=\"$(cd \"${SCRIPT_DIR}/..\" && pwd)\"\n"],
            )?;
            // Rendering first would hide a drifted unit.
            between(
                script,
                "\n_check_user_units \"$_rpm_source_root\"\n",
                "\nwhile IFS= read -r _unit; do",
            );
            assert_eq!(
                setting(&["unit_projection", "max_undeclared_user"]).as_integer(),
                Some(0)
            );
            let function = between(script, "_check_user_units() (", "\n)\n");
            let dir = tempfile::tempdir()?;
            let units = dir.path().join("usr/lib/systemd/user");
            write(&dir.path().join("usr/share/mios/mios.toml"), "[unit_projection]\nmax_drift = 0\nmax_undeclared_user = 0\n[user_units.\"mios.service\".Service]\nExecStart = \"/usr/bin/mios\"\n");
            write(
                &units.join("mios.service"),
                "[Service]\nExecStart=/usr/bin/mios\n",
            );
            let script = format!("{function}\n)\n_check_user_units .");
            let check = |live: &str| bake(&script, dir.path()).env("MIOS_LIVE_APPLY", live);
            let git = |line: &str| run("git").args(line.split(' ')).dir(dir.path()).ok();
            git("init -q")?;
            git("add .")?;
            check("0").ok()?;
            write(
                &units.join("pipewire.service"),
                "[Service]\nExecStart=/usr/bin/pipewire\n",
            );
            // A live host keeps the distribution's units beside ours, so only tracked ones count there.
            check("1").ok()?;
            has(
                &check("0").refused("UNDECLARED pipewire.service")?,
                &["CEILING"],
            )?;
            git("add .")?;
            check("1").refused("UNDECLARED pipewire.service")?;
            Ok(())
        },
    ),
    (
        "the compositor bake writes the shipped key bindings",
        || {
            if !installed("python3") {
                return skip("no python3");
            }
            let dir = tempfile::tempdir()?;
            let source = between(
                text(BAKE),
                "python3 -c 'import json,sys; sys.path",
                "rm -f /tmp/mios-keybindings-build.json",
            )
            .replace("/tmp/mios-keybindings-build.json", "export.json")
            .replace(
                "\"/usr/lib/mios\"",
                &format!("{:?}", repo().join("usr/lib/mios")),
            )
            .replace("pathlib.Path(\"/\")", "pathlib.Path(\"out\")");
            let render = |source: &str| {
                bake(source, dir.path())
                    .env("MIOS_TOML_ROOT", repo())
                    .env("PYTHONDONTWRITEBYTECODE", "1")
                    .env("MIOS_HOST_TOML", "/nonexistent.toml")
            };
            render(&source).ok()?;
            let written = run("find")
                .args(["out", "-type", "f"])
                .dir(dir.path())
                .ok()?;
            assert!(written.lines().count() > 1, "{written}");
            for path in written.lines() {
                let shipped = path.trim_start_matches("out/");
                assert!(
                    fs::read_to_string(dir.path().join(path))? == text(shipped),
                    "{shipped} differs from the bake"
                );
            }
            // The bake once handed over the key bindings alone.
            let alone = source.replace(
                "mios_toml.load_merged()",
                "{\"keybindings\": mios_toml.load_merged()[\"keybindings\"]}",
            );
            render(&alone).refused("[theme.tmux.console] is missing")?;
            Ok(())
        },
    ),
];
