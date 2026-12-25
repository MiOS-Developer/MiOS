// AI-hint: Tests of MiOS-Mons (settings, configurator fields, save rules, terminal rendering) and of the Windows wallpaper program's build and install.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tools/native/mios-mons, tools/native/mios-wallpaperd, build-mios.ps1, usr/share/mios/mios.toml
use crate::support::*;
use std::collections::HashMap;
use toml::Value;

/// Plays a sample game in a terminal of its own: waits for the first screen, types `keys`, then `quit`.
fn play(term: &str, size: [i64; 2], options: &str, keys: &str) -> Result<Done, String> {
    let dir = tempfile::tempdir().unwrap();
    let verify = |key| setting(&["mons", "verify", key]).as_str().unwrap();
    let game = format!(
        "stty cols {} rows {}; exec bash tools/lib/native.sh mios-mons --sample {options}",
        size[0], size[1]
    );
    let script = r#"left() { grep -qsF '[?1049l' "$LOG"; }
        { for _ in $(seq 200); do grep -qsF "$ENTER" "$LOG" && break; sleep .05; done; sleep .5
          [ -z "$KEYS" ] || { printf %s "$KEYS"; sleep 1; if left; then echo 'quit by itself' >&2; fi; }
          printf %s "$QUIT"; for _ in $(seq 100); do left && break; sleep .05; done
        } | script -qefc "$GAME" "$LOG""#;
    run("bash")
        .args(["-c", script])
        .env("LOG", dir.path().join("log"))
        .env("SHELL", "/bin/sh")
        .env("TERM", term)
        .env("GAME", game)
        .env("ENTER", verify("enter_sequence"))
        .env("KEYS", keys)
        .env("QUIT", verify("quit_key"))
        .done()
        .map_err(|e| e.to_string())
}

/// The configurator's fields by dotted key.
fn fields(value: &'static Value, found: &mut HashMap<&'static str, &'static Value>) {
    if let Some(key) = value.get("key").and_then(Value::as_str) {
        found.insert(key, value);
    }
    match value {
        Value::Table(table) => table.values().for_each(|v| fields(v, found)),
        Value::Array(list) => list.iter().for_each(|v| fields(v, found)),
        _ => {}
    }
}
fn allows(field: &Value, value: &Value) -> bool {
    let options = field.get("options").and_then(Value::as_array);
    let bound = |name| field.get(name).and_then(Value::as_integer);
    options.is_none_or(|all| all.contains(value))
        && value.as_integer().is_none_or(|n| {
            bound("min").is_none_or(|min| n >= min) && bound("max").is_none_or(|max| n <= max)
        })
}

pub const CASES: &[Case] = &[
    (
        "the game fits its install settings and its launcher entry",
        || {
            let of = |key| setting(&["mons_install", key]);
            let number = |key| of(key).as_integer().unwrap();
            let (binary, native) = (of("binary"), setting(&["build", "native"]));
            let category = &native["categories"][of("category").as_str().unwrap()];
            assert!(category["binaries"].as_array().unwrap().contains(binary));
            assert!(!native["windows_only"].as_array().unwrap().contains(binary));
            let path = format!(
                "{}/{}",
                category["install_dir"].as_str().unwrap(),
                binary.as_str().unwrap()
            );
            let entries = setting(&["terminal", "tuis"]).as_array().unwrap();
            let entry = entries.iter().find(|e| e["id"] == *binary).unwrap();
            assert_eq!(entry["argv"][0].as_str(), Some(&*path));
            let detailed = |key| {
                setting(&["mons", "presentation", key])
                    .as_integer()
                    .unwrap()
            };
            assert!(number("min_cols") >= detailed("min_width"));
            assert!(number("min_rows") * 2 >= detailed("min_height"));
            assert!(number("min_cols") <= number("launch_cols"));
            assert!(number("min_rows") <= number("launch_rows"));
            Ok(())
        },
    ),
    (
        "every game setting has a configurator field that allows its default",
        || {
            let mut found = HashMap::new();
            settings().values().for_each(|v| fields(v, &mut found));
            for (scope, path) in [("mons.", &["mons"][..]), ("mons.game.", &["mons", "game"])] {
                for (key, value) in setting(path).as_table().unwrap() {
                    if key != "palette" && (value.is_table() || value.is_array()) {
                        continue;
                    }
                    let name = format!("{scope}{key}");
                    let field = found.get(&*name).ok_or(format!("no field for {name}"))?;
                    assert!(allows(field, value), "{name} forbids its default {value}");
                }
            }
            for (key, good, bad) in [
                ("renderer", Value::from("braille"), Value::from("sixel")),
                ("color", "rgb".into(), "neon".into()),
                ("scale", 8.into(), 102.into()),
                ("tick_ms", 16.into(), 0.into()),
            ] {
                let field = found[&*format!("mons.{key}")];
                assert!(allows(field, &good) && !allows(field, &bad), "{key}");
            }
            Ok(())
        },
    ),
    (
        "the game reads and refuses saves as its settings say",
        || {
            let policy = setting(&["mons_persistence"]);
            let number = |key| policy[key].as_integer().unwrap();
            let folder = &policy["state_directory"];
            assert_eq!(folder, setting(&["mons", "state_directory"]));
            // The game knows only these; its own tests cover how it acts on them.
            for (key, only) in [
                ("time_source", "ticks"),
                ("offline_policy", "freeze"),
                ("paused_policy", "freeze"),
                ("write_policy", "atomic-replace"),
                ("instance_ownership", "single-writer-lock"),
            ] {
                assert_eq!(policy[key].as_str(), Some(only), "{key}");
            }
            let schema = |n| format!(r#"{{"schema":{n},"game":{{}}}}"#);
            let (oldest, newest) = (number("min_readable_schema"), number("save_schema"));
            let limit = number("max_save_bytes") as usize;
            // A known schema and an allowed size get past that check and fail on the empty game.
            for (save, why) in [
                (schema(oldest - 1), "unsupported save schema"),
                (schema(oldest), "missing field"),
                (schema(newest), "save is missing"),
                (schema(newest + 1), "unsupported save schema"),
                (" ".repeat(limit), "EOF"),
                (" ".repeat(limit + 1), "save exceeds"),
            ] {
                let state = tempfile::tempdir()?;
                let pet = state.path().join(folder.as_str().unwrap()).join("pet.json");
                write(&pet, &save);
                native("mios-mons")
                    .args(["--snapshot", "--root", "."])
                    .env("XDG_STATE_HOME", state.path())
                    .refused(why)?;
                assert_eq!(std::fs::read_to_string(&pet)?, save, "the save was changed");
            }
            Ok(())
        },
    ),
    (
        "the game draws each terminal's glyphs and gives the terminal back",
        || {
            if !installed("script") {
                return skip("script (util-linux) is not installed");
            }
            let verify = setting(&["mons", "verify"]);
            let of = |key| verify[key].as_str().unwrap();
            let install = |key| setting(&["mons_install", key]);
            assert_eq!(install("quit_key"), &verify["quit_key"]);
            assert_eq!(install("launch_args"), &Value::from(vec!["--sample"]));
            let mut plays = vec![(
                "launch",
                "xterm-256color",
                "auto",
                "any",
                ["launch_cols", "launch_rows"].map(|key| install(key).as_integer().unwrap()),
            )];
            for profile in verify["profiles"].as_array().unwrap() {
                let of = |key| profile[key].as_str().unwrap();
                let size = [0, 1].map(|i| profile["size"][i].as_integer().unwrap());
                plays.push((of("name"), of("term"), of("renderer"), of("glyph"), size));
            }
            for name in [
                "linux-vt-ascii",
                "utf8-half-block",
                "utf8-braille",
                "short-wide-pane",
                "zero-size-pane",
            ] {
                assert!(plays.iter().any(|play| play.0 == name), "no profile {name}");
            }
            std::thread::scope(|scope| {
                for (name, term, renderer, glyph, size) in plays {
                    scope.spawn(move || {
                        let options = format!("--seed 513 --dialogs inline --renderer {renderer}");
                        let done = play(term, size, &options, "").unwrap();
                        let out = &done.out;
                        assert_eq!(done.code, 0, "{name}: {done:?}");
                        assert!(out.starts_with(of("enter_sequence")), "{name}: {out:?}");
                        assert!(out.ends_with(of("restore_tail")), "{name}: {out:?}");
                        let braille = out.contains(|c| ('\u{2800}'..'\u{2900}').contains(&c));
                        let half = out.contains(['▀', '▄']);
                        if glyph == "any" {
                            assert!(out.len() > 200, "{name}");
                        } else {
                            let drawn = (braille, half);
                            assert_eq!(
                                drawn,
                                (glyph == "braille", glyph == "half-block"),
                                "{name}"
                            );
                        }
                        assert!(glyph != "ascii" || out.is_ascii(), "{name}: {out:?}");
                    });
                }
            });
            Ok(())
        },
    ),
    ("releasing the quit key does not quit the game", || {
        if !installed("script") {
            return skip("script (util-linux) is not installed");
        }
        let of = |key| setting(&["mons", "verify", key]).as_str().unwrap();
        let play = |keys| play("xterm-256color", [100, 40], "--renderer half-block", keys);
        let released = play(of("key_release_sequence"))?;
        lacks(&released.err, &["quit by itself"])?;
        assert_eq!(released.code, 0, "{released:?}");
        assert_eq!(released.out.matches(of("restore_tail")).count(), 1);
        // Pressing it does quit, so the check above can fail.
        has(&play(of("quit_key"))?.err, &["quit by itself"])
    }),
    (
        "the game prints plain text on a dumb terminal or into a pipe",
        || {
            let dumb = setting(&["mons", "verify", "dumb_term"]).as_str().unwrap();
            for term in ["xterm-256color", dumb] {
                let game = native("mios-mons").args(["--sample", "--renderer", "braille"]);
                let out = game.env("TERM", term).ok()?;
                has(&out, &["Snapshot only"])?;
                assert!(out.is_ascii() && !out.contains('\x1b'), "{term}: {out:?}");
            }
            if !installed("script") {
                return skip("script (util-linux) is not installed");
            }
            let game = "exec bash tools/lib/native.sh mios-mons --sample --renderer braille";
            let shown = run("script").args(["-qefc", game, "/dev/null"]);
            let out = shown.env("TERM", dumb).env("SHELL", "/bin/sh").ok()?;
            has(&out, &["Snapshot only"])?;
            lacks(&out, &["\x1b[?1049h"])
        },
    ),
    (
        "the wallpaper program is built for Windows and shows a page we ship",
        || {
            let windows = setting(&["build", "native", "windows"]);
            let shared = setting(&["build", "native", "windows_shared"]);
            assert!(shared
                .as_array()
                .unwrap()
                .contains(&"mios-wallpaperd".into()));
            let cargo: toml::Table = text("tools/native/.cargo/config.toml").parse()?;
            let target = &cargo["target"];
            let gnu = &target["x86_64-pc-windows-gnu"];
            assert_eq!(gnu["linker"].as_str(), Some("x86_64-w64-mingw32-gcc"));
            for built in [gnu, &target[windows["target"].as_str().unwrap()]] {
                assert_eq!(built["rustflags"], windows["rustflags"]);
            }
            let page = setting(&["theme", "wallpaper", "html_path"])
                .as_str()
                .unwrap();
            assert!(repo().join(&page[1..]).is_file(), "{page}");
            has(text("tools/native/mios-wallpaperd/src/main.rs"), &[page])
        },
    ),
    (
        "only a checked wallpaper program replaces the installed one",
        || {
            let installer = text("build-mios.ps1");
            let start = installer
                .find("\nfunction Install-MiosNativeWindowsArtifact(")
                .unwrap();
            let function = installer[start..].split("\n}").next().unwrap();
            let engine = text("src/mios-rs/mios-build/src/verification.rs");
            let start = engine.find("\npub fn windows_build(").unwrap();
            let build = engine[start..].split("\n}").next().unwrap();
            let target = setting(&["build", "native", "windows", "target"])
                .as_str()
                .unwrap();
            // Each list must match in this order: build in the builder, check, publish; register only when elevated.
            for (whole, steps) in [
            (function, vec![
                format!(r"\$policy\.target -notin @\([^)]*'{target}'[^)]*\)"),
                r"miosd native-windows-build --root \$linuxRoot --binary \$Binary --target-dir /var/tmp/".into(),
                r"miosd native-artifact-check \$linuxPending --platform windows[^\n]*\n[^\n]*throw".into(),
                r"\[IO\.File\]::Move\(\$pending, \$Destination".into(),
            ]),
            (installer, vec![
                r"\$svcName = 'MiOS-Wallpaper-Service'".into(),
                r"\$wallpaperServiceName = if \(\$script:IsAdmin\) \{ \$svcName \} else \{ '' \}".into(),
                r"Install-MiosNativeWindowsArtifact -Root \$MiosRepoDir -Machine \$DevDistro -Binary 'mios-wallpaperd' -Destination \$wallpaperd_exe -ServiceName \$wallpaperServiceName".into(),
                r"if \(\$script:IsAdmin\) \{".into(),
                r"sc\.exe create \$svcName".into(),
            ]),
            (build, vec![
                r#"artifact_check\(root, &artifact, "windows""#.into(),
                r"std::fs::copy\(&artifact, &staged\)".into(),
            ]),
        ] {
            let mut from = 0;
            for step in steps {
                let regex = regex::Regex::new(&step)?;
                // An extra copy or registration before its turn is as bad as a missing one; only the plain `if` repeats.
                let early = !step.starts_with("if ") && regex.find(whole).is_some_and(|m| m.start() < from);
                let found = regex.find_at(whole, from).filter(|_| !early);
                from = found.ok_or(format!("missing or out of order: {step}"))?.end();
            }
        }
            // The same command line as the installer's, on a file that is no Windows program.
            let file = tempfile::NamedTempFile::new()?;
            std::fs::write(file.path(), "MZ".repeat(60_000))?;
            native("miosd")
                .args(["native-artifact-check", file.path().to_str().unwrap()])
                .args(["--platform", "windows", "--root", "."])
                .refused("invalid PE64 executable")?;
            Ok(())
        },
    ),
];
