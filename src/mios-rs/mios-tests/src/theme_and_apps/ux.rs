// AI-hint: Tests of desktop feedback, login and look: the tmux, GTK and Windows colours, the prompt, the diff auditor and the compositor bake.
// AI-related: src/mios-rs/mios-tests/src/support.rs, automation/65-bake-hyprland.sh, usr/share/mios/windows/mios-native-client-setup.ps1, tools/native/mios-service-core/src/tmux_theme.rs
use super::session::needs;
use crate::support::*;
use serde_json::Value;
use std::{error::Error, fs, path::Path};

const BAKE: &str = "automation/65-bake-hyprland.sh";

/// Lines of the bake script, run against this checkout instead of an image root.
fn bake(script: &str, dir: &Path) -> Run {
    let unit_gen = r#"bash "$REPO/tools/lib/native.sh" mios-unit-gen"#;
    let script = script.replace("/usr/libexec/mios/mios-unit-gen", unit_gen);
    run("bash")
        .args(["-euo", "pipefail", "-c", &script])
        .env("REPO", repo().canonicalize().unwrap())
        .dir(dir)
}

/// The text from `start` up to `end`.
pub(super) fn between(whole: &'static str, start: &str, end: &str) -> &'static str {
    let from = whole.find(start).unwrap_or_else(|| panic!("no {start}"));
    let size = whole[from..]
        .find(end)
        .unwrap_or_else(|| panic!("no {end}"));
    &whole[from..from + size]
}

pub const CASES: &[Case] = &[
    ("tmux follows the settings or refuses them", || {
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
        // The login greeter chooses its own glyphs.
        let greeter = regex::Regex::new("(?m)^# mios-greeter.*$")?;
        let check = |settings: &str, wanted: &str, unwanted: &str| -> Check {
            render(settings, settings.contains("remote")).ok()?;
            let config = greeter.replace(&read("tmux.conf")?, "").into_owned();
            has(&config, &[wanted])
                .and_then(|()| lacks(&config, &[unwanted]))
                .map_err(|e| format!("{settings}: {e}").into())
        };
        let (pane, bar) = ("window-active-style \"bg=", "status-style \"bg=");
        let (clear, solid) = (["default,", "#"], ["#", "default"]);
        for (settings, style, [wanted, unwanted]) in [
            ("tmux.pane_background = 'terminal'", pane, clear),
            ("tmux.pane_background = 'theme'", pane, solid),
            (
                "acrylic = true, opacity = 50, tmux.status_background = 'auto'",
                bar,
                clear,
            ),
            (
                "acrylic = false, tmux.status_background = 'auto'",
                bar,
                solid,
            ),
            ("tmux.status_background = 'terminal'", bar, clear),
        ] {
            let [wanted, unwanted] = [
                format!("set -g {style}{wanted}"),
                format!("{style}{unwanted}"),
            ];
            check(&format!("theme = {{ {settings} }}"), &wanted, &unwanted)?;
        }
        let bottom = "theme.tmux = { status_position = 'bottom', status_interval_s = 7 }";
        check(bottom, "set -g status-interval 7\n", "status-position top")?;
        let minimal = "# Minimal Status Line Formatting";
        let (rounded, glyph) = ("# Rounded Glyph Formatting", "\u{e0b6}");
        let arrow = setting(&["theme", "prompt", "powerline_right"]);
        check("theme.font.family = 'SSH Plain Mono'", minimal, glyph)?;
        for (settings, wanted, unwanted) in [
            ("style = 'rounded'", glyph, minimal),
            ("style = 'powerline'", arrow.as_str().unwrap(), minimal),
            // These two log in over SSH.
            ("remote_glyph_mode = 'auto'", minimal, rounded),
            ("remote_glyph_mode = 'nerd'", glyph, minimal),
        ] {
            let nerd = "theme.font.family = 'Any Nerd Font'\ntheme.tmux.";
            check(&[nerd, settings].concat(), wanted, unwanted)?;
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
            &["\" u new-window -c", "set -g status-style \"bg=#123456"],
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
    }),
    ("one accent colour reaches Windows and GTK", || {
        let dir = tempfile::tempdir()?;
        let (user, out) = (dir.path().join("user.toml"), dir.path().join("theme"));
        let colours = "{ accent = '#1A407E', ansi_4_blue = '#1A407F' }";
        write(&user, &format!("colors = {colours}"));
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
            let sync = |more: &[&str]| -> Check {
                let tool = miosd("theme_sync.py")
                    .args(["--target", target, "--json", option])
                    .args([&out])
                    .args(more);
                let said = tool
                    .env("MIOS_TOML_ROOT", repo())
                    .env("MIOS_USER_TOML", &user)
                    .ok()?;
                let said: Value = serde_json::from_str(&said)?;
                assert_eq!(
                    (&said["target"], &said["palette"]["accent"]),
                    (&target.into(), &"#1A407E".into())
                );
                Ok(())
            };
            sync(&["--mock"])?;
            assert!(!out.exists(), "a mock run wrote {option}");
            sync(&[])?;
            has(&fs::read_to_string(&out)?, wanted)?;
            fs::remove_file(&out)?;
        }
        Ok(())
    }),
    ("Windows gets the local and the remote prompt", || {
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
            let theme = format!("theme.prompt.remote_glyph_mode = '{glyphs}'");
            write(&user, &theme);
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
            let prompt: Value = serde_json::from_str(&prompt)?;
            assert!(prompt["blocks"]
                .as_array()
                .is_some_and(|blocks| !blocks.is_empty()));
        }
        Ok(())
    }),
    ("the diff auditor stages exactly what was decided", || {
        let dir = tempfile::tempdir()?;
        let staged = dir.path().join("staged.json");
        let audit = |line: &str| -> Result<Value, Box<dyn Error>> {
            let tool = miosd("diff_auditor.py").args(["--mock", "--json"]);
            let tool = tool.args(["--ledger", "/nonexistent/ledger.json", "--staged-out"]);
            let said = tool.args([&staged]).args(line.split(' ')).ok()?;
            Ok(serde_json::from_str(&said)?)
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
    ("the wallpaper unit starts the set program", || {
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
    }),
    ("the bake renders an operator's window gap", || {
        // It once checked the shipped files instead, so a tuned gap failed the build.
        let script = text(BAKE);
        let generators = between(script, "for _gen in", "done");
        has(generators, &["ux/wm_config_gen.py", "--write-fixture /\n"])?;
        lacks(script, &["--check-fixture"])?;
        let dir = tempfile::tempdir()?;
        let settings = dir.path().join("mios.toml");
        let gap = regex::Regex::new(r"(?m)^wm_gaps_outer_px\s*=\s*\d+")?;
        let own = gap.replace(text("usr/share/mios/mios.toml"), "wm_gaps_outer_px = 31");
        write(&settings, &own);
        let render = miosd("wm_config_gen.py")
            .args(["--write-fixture"])
            .args([dir.path()]);
        render.env("MIOS_VENDOR_TOML", &settings).ok()?;
        for (file, line) in [
            ("hyprland/hyprland.conf", "gaps_out = 31\n"),
            ("sway/config", "gaps outer 31\n"),
        ] {
            let file = dir.path().join("usr/share/mios").join(file);
            has(&fs::read_to_string(file)?, &[line])?;
        }
        Ok(())
    }),
    ("the bake checks only MiOS's own user units", || {
        let script = text(BAKE);
        let checks = script.matches("--user --check").count();
        assert_eq!(checks, 1, "one unit check, in the function");
        let root = "\n_rpm_source_root=\"$(cd \"${SCRIPT_DIR}/..\" && pwd)\"\n";
        has(script, &[root])?;
        // Rendering first would hide a drifted unit.
        between(
            script,
            "\n_check_user_units \"$_rpm_source_root\"\n",
            "\nwhile IFS= read -r _unit; do",
        );
        let most = setting(&["unit_projection", "max_undeclared_user"]);
        assert_eq!(most.as_integer(), Some(0));
        let function = between(script, "_check_user_units() (", "\n)\n");
        let dir = tempfile::tempdir()?;
        let units = dir.path().join("usr/lib/systemd/user");
        let settings = r#"
unit_projection = { max_drift = 0, max_undeclared_user = 0 }
user_units."mios.service".Service.ExecStart = "/usr/bin/mios"
"#;
        write(&dir.path().join("usr/share/mios/mios.toml"), settings);
        let unit = |name: &str| {
            let service = format!("[Service]\nExecStart=/usr/bin/{name}\n");
            write(&units.join(name).with_extension("service"), &service);
        };
        unit("mios");
        let script = format!("{function}\n)\n_check_user_units .");
        let check = |live: &str| bake(&script, dir.path()).env("MIOS_LIVE_APPLY", live);
        let git = |line: &str| run("git").args(line.split(' ')).dir(dir.path()).ok();
        git("init -q")?;
        git("add .")?;
        check("0").ok()?;
        unit("pipewire");
        // A live host keeps the distribution's units beside ours, so only tracked ones count there.
        check("1").ok()?;
        let said = check("0").refused("UNDECLARED pipewire.service")?;
        has(&said, &["CEILING"])?;
        git("add .")?;
        check("1").refused("UNDECLARED pipewire.service")?;
        Ok(())
    }),
    ("the bake writes the shipped key bindings", || {
        needs(&["python3"])?;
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
    }),
];
