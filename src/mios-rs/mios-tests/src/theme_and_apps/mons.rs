// AI-hint: Tests of MiOS-Mons (settings, configurator fields, save rules, terminal rendering) and of the Windows wallpaper program's build and install.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tools/native/mios-mons, tools/native/mios-wallpaperd, build-mios.ps1, usr/share/mios/mios.toml
use super::{needs, ux::between};
use crate::support::*;
use std::{collections::HashMap, error::Error};
use toml::Value;

const QUIT_KEY: &str = "q";
/// The alternate screen, entered before the first frame.
const ENTER: &str = "\x1b[?1049h";
/// Paste, mouse and focus reports off, the screen left, the cursor shown.
const RESTORE: &str = "\x1b[?2004l\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1004l\x1b[?1049l\x1b[?25h";
/// The keyboard protocol's release of the quit key.
const KEY_RELEASE: &str = "\x1b[113;1:3u";
/// Name, TERM, renderer, glyph class and size.
const PROFILES: [(&str, &str, &str, &str, [i64; 2]); 5] = [
    ("linux-vt-ascii", "linux", "ascii", "ascii", [80, 24]),
    (
        "utf8-half-block",
        "xterm-256color",
        "half-block",
        "half-block",
        [100, 40],
    ),
    (
        "utf8-braille",
        "xterm-256color",
        "braille",
        "braille",
        [100, 40],
    ),
    (
        "short-wide-pane",
        "xterm-256color",
        "braille",
        "none",
        [120, 3],
    ),
    (
        "zero-size-pane",
        "xterm-256color",
        "braille",
        "none",
        [0, 0],
    ),
];

/// Plays a sample game in a terminal of its own: waits for the first screen, types `keys`, then `quit`.
fn play(term: &str, size: [i64; 2], options: &str, keys: &str) -> Result<Done, Box<dyn Error>> {
    let dir = tempfile::tempdir().unwrap();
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
        .env("ENTER", ENTER)
        .env("KEYS", keys)
        .env("QUIT", QUIT_KEY)
        .done()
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
    ("the game fits its install and launcher entry", || {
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
    }),
    ("every game setting fits a configurator field", || {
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
    }),
    ("the game reads only saves its settings allow", || {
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
    }),
    ("the game draws, then gives the terminal back", || {
        needs(&["script"])?;
        let install = |key| setting(&["mons_install", key]);
        assert_eq!(install("quit_key").as_str(), Some(QUIT_KEY));
        assert_eq!(install("launch_args"), &Value::from(vec!["--sample"]));
        let mut plays = vec![(
            "launch",
            "xterm-256color",
            "auto",
            "any",
            ["launch_cols", "launch_rows"].map(|key| install(key).as_integer().unwrap()),
        )];
        plays.extend(PROFILES);
        std::thread::scope(|scope| {
            for (name, term, renderer, glyph, size) in plays {
                scope.spawn(move || {
                    let options = format!("--seed 513 --dialogs inline --renderer {renderer}");
                    let done = play(term, size, &options, "").unwrap();
                    let out = &done.out;
                    assert_eq!(done.code, 0, "{name}: {done:?}");
                    assert!(out.starts_with(ENTER), "{name}: {out:?}");
                    assert!(out.ends_with(RESTORE), "{name}: {out:?}");
                    let braille = out.contains(|c| ('\u{2800}'..'\u{2900}').contains(&c));
                    let half = out.contains(['▀', '▄']);
                    match glyph {
                        "any" => assert!(out.len() > 200, "{name}"),
                        _ => assert_eq!(
                            (braille, half),
                            (glyph == "braille", glyph == "half-block"),
                            "{name}"
                        ),
                    }
                    assert!(glyph != "ascii" || out.is_ascii(), "{name}: {out:?}");
                });
            }
        });
        Ok(())
    }),
    ("releasing the quit key does not quit the game", || {
        needs(&["script"])?;
        let play = |keys| play("xterm-256color", [100, 40], "--renderer half-block", keys);
        let released = play(KEY_RELEASE)?;
        lacks(&released.err, &["quit by itself"])?;
        assert_eq!(released.code, 0, "{released:?}");
        assert_eq!(released.out.matches(RESTORE).count(), 1);
        // Pressing it does quit, so the check above can fail.
        has(&play(QUIT_KEY)?.err, &["quit by itself"])
    }),
    ("dumb terminals and pipes get plain text", || {
        let dumb = "dumb";
        for term in ["xterm-256color", dumb] {
            let game = native("mios-mons").args(["--sample", "--renderer", "braille"]);
            let out = game.env("TERM", term).ok()?;
            has(&out, &["Snapshot only"])?;
            assert!(out.is_ascii() && !out.contains('\x1b'), "{term}: {out:?}");
        }
        needs(&["script"])?;
        let game = "exec bash tools/lib/native.sh mios-mons --sample --renderer braille";
        let shown = run("script").args(["-qefc", game, "/dev/null"]);
        let out = shown.env("TERM", dumb).env("SHELL", "/bin/sh").ok()?;
        has(&out, &["Snapshot only"])?;
        lacks(&out, &["\x1b[?1049h"])
    }),
    ("Windows gets a wallpaper program and its page", || {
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
    }),
    ("only a checked wallpaper program is installed", || {
        let installer = text("build-mios.ps1");
        let publish = between(
            installer,
            "\nfunction Install-MiosNativeWindowsArtifact(",
            "\n}",
        );
        let engine = text("src/mios-rs/mios-build/src/verification.rs");
        let build = between(engine, "\npub fn windows_build(", "\n}");
        let target = setting(&["build", "native", "windows", "target"]);
        let refuses = format!(
            r"\$policy\.target -notin @\([^)]*'{}'[^)]*\)",
            target.as_str().unwrap()
        );
        let elevated = r"if \(\$script:IsAdmin\) \{";
        // Each pattern must match after the one before it. An extra copy or registration before
        // its turn is as bad as a missing one; only `elevated` repeats.
        let in_order = |whole: &str, steps: &[&str]| -> Check {
            let mut from = 0;
            for step in steps {
                let regex = regex::Regex::new(step)?;
                let first = regex.find(whole).map(|m| m.start());
                let early = *step != elevated && first.is_some_and(|first| first < from);
                let found = regex.find_at(whole, from).filter(|_| !early);
                from = found
                    .ok_or(format!("missing or out of order: {step}"))?
                    .end();
            }
            Ok(())
        };
        // Build in the builder, check, publish; register only when elevated.
        in_order(
            publish,
            &[
                &refuses,
                r"miosd native-windows-build --root \$linuxRoot --binary \$Binary --target-dir /var/tmp/",
                r"miosd native-artifact-check \$linuxPending --platform windows[^\n]*\n[^\n]*throw",
                r"\[IO\.File\]::Move\(\$pending, \$Destination",
            ],
        )?;
        let install = [
            r"Install-MiosNativeWindowsArtifact -Root \$MiosRepoDir -Machine \$DevDistro",
            r"-Binary 'mios-wallpaperd' -Destination \$wallpaperd_exe",
            r"-ServiceName \$wallpaperServiceName",
        ];
        in_order(
            installer,
            &[
                r"\$svcName = 'MiOS-Wallpaper-Service'",
                r"\$wallpaperServiceName = if \(\$script:IsAdmin\) \{ \$svcName \} else \{ '' \}",
                &install.join(" "),
                elevated,
                r"sc\.exe create \$svcName",
            ],
        )?;
        in_order(
            build,
            &[
                r#"artifact_check\(root, &artifact, "windows""#,
                r"std::fs::copy\(&artifact, &staged\)",
            ],
        )?;
        // The same command line as the installer's, on a file that is no Windows program.
        let file = tempfile::NamedTempFile::new()?;
        std::fs::write(file.path(), "MZ".repeat(60_000))?;
        native("miosd")
            .args(["native-artifact-check", file.path().to_str().unwrap()])
            .args(["--platform", "windows", "--root", "."])
            .refused("invalid PE64 executable")?;
        Ok(())
    }),
];
