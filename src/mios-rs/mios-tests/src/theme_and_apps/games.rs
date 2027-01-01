// AI-hint: Tests of the game library: one entry for each game, what a record may not say, the launch command, and the state copies taken from a running emulator.
// AI-related: src/mios-rs/mios-tests/src/theme_and_apps.rs, src/mios-rs/mios-runtime/src/port/mios_game_catalogue.rs, src/mios-rs/mios-runtime/src/port/retroarch_savestate.rs, src/mios-rs/mios-runtime/src/port/retroarch_vault.rs
use super::{rows, Tree};
use crate::support::*;
use serde_json::{json, Value};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        ffi::OsStringExt,
        fs::{symlink, MetadataExt, PermissionsExt},
    },
    path::Path,
    thread,
    time::{Duration, Instant},
};

const LIBRARY: &str = r#"
[gaming.catalogue]
copy_per_device = false
allow_external_acquisition = false
control_socket_public = false
launcher_bin = "/usr/bin/retroarch"
storage_backends = ["smb", "nfs", "cephfs"]
default_storage_backend = "smb"
[gaming.catalogue.trusted_cores]
psx = "/usr/lib64/libretro/swanstation_libretro.so"
ps2 = "/usr/lib64/libretro/pcsx2_libretro.so"
"#;

/// One record of a game, with `set` in place of its own fields; null leaves a field out.
fn record(set: Value) -> Value {
    let mut all = json!({
        "verified": true, "platform": "psx", "serial": "SLUS-00594", "title": "Solid",
        "disc": 1, "rel_path": "psx/Solid (Disc 1).chd",
    });
    for (key, value) in set.as_object().unwrap() {
        match value {
            Value::Null => drop(all.as_object_mut().unwrap().remove(key)),
            value => all[key] = value.clone(),
        }
    }
    all
}
fn catalogue(tree: &Tree, settings: &str, records: &str) -> Run {
    tree.put("mios.toml", settings);
    write(&tree.at("records.json"), records);
    miosd("mios-game-catalogue")
        .args(["--ssot"])
        .args([tree.at("mios.toml")])
        .args(["--records-json"])
        .args([tree.at("records.json")])
}

/// A stand-in for the emulator and the responder beside it: answers on the two FIFOs, with one thing wrong.
struct Player {
    tree: Tree,
    settings: toml::Table,
}
impl Player {
    fn new() -> Player {
        let tree = Tree::new();
        for name in ["request", "response"] {
            let fifo = tree.at(name);
            run("mkfifo")
                .args(["-m", "600"])
                .args([&fifo])
                .ok()
                .unwrap();
        }
        let shipped = setting(&["ps5", "retroarch", "savestate"]);
        let mut settings = shipped.as_table().unwrap().clone();
        for (key, value) in [
            ("snapshot_dir", "copies"),
            ("stdin_fifo", "request"),
            ("response_fifo", "response"),
            ("operation_lock", "busy"),
            ("retroarch_config", "retroarch.cfg"),
        ] {
            let path = tree.at(value).to_string_lossy().into_owned();
            settings.insert(key.into(), path.into());
        }
        let mut player = Player { tree, settings };
        player
            .set("enabled = true\ntransport = \"trusted-fifo\"\ntrusted_responder_id = \"helper\"");
        player
    }
    fn set(&mut self, lines: &str) {
        let lines: toml::Table = lines.parse().unwrap();
        self.settings.extend(lines);
    }
    fn tool(&self) -> Run {
        let own = toml::Value::Table(self.settings.clone());
        let all = json!({"ps5": {"retroarch": {"savestate": own}}});
        write(&self.tree.at("mios.toml"), &toml::to_string(&all).unwrap());
        miosd("retroarch_savestate.py")
            .args(["--config"])
            .args([self.tree.at("mios.toml")])
    }
    /// What the stand-in writes for `command`, the `turn`th one.
    fn answer(&self, odd: &str, turn: usize, asked: &Value) -> Vec<u8> {
        let state = self.tree.at("states/a.state");
        let command = asked["command"].as_str().unwrap_or("GET_STATUS");
        let (mut said, mut own) = (command.to_owned(), json!({}));
        let mut playing = if odd == "paused" { "PAUSED" } else { "PLAYING" };
        if odd == "closed while saving" && turn == 3 {
            playing = "CONTENTLESS";
        }
        if command == "GET_STATUS" {
            said = format!("GET_STATUS {playing} psx,Solid");
            own = json!({"state": playing, "system": "psx", "content": "Solid"});
        } else if odd != "nothing written" {
            let text = if odd == "empty state" { "" } else { "state" };
            fs::write(&state, text).unwrap();
            if odd == "linked state" {
                fs::rename(&state, self.tree.at("states/real")).unwrap();
                symlink("real", &state).unwrap();
            }
        }
        let id = asked.get("request_id").or(asked.get("id")).unwrap();
        let mut reply = json!({
            "jsonrpc": "2.0", "id": id,
            "result": {"isError": false, "content": [{"type": "text", "text": said}], "structuredContent": own},
        });
        if asked.get("responder_id").is_some() {
            reply = json!({
                "request_id": id, "responder_id": "helper", "session_id": "one", "command": command,
                "mcp_response": reply,
                "status": {
                    "status": playing, "system": "psx", "content": "Solid", "core": "SwanStation",
                    "game_id": "SLUS-00594", "state_path": state, "operation": "idle",
                },
            });
        }
        let changed = match odd {
            "another core" => Some(("/status/core", json!("mystery"))),
            "another game" if turn == 1 => Some(("/status/game_id", json!("SLUS-2"))),
            "climbing name" => Some(("/status/game_id", json!("../x"))),
            "memory card" => Some(("/status/state_path", json!("/a/b.srm"))),
            "relative state" => Some(("/status/state_path", json!("a.state"))),
            "busy" => Some(("/status/operation", json!("saving"))),
            "other status" => Some(("/status/content", json!("Other"))),
            "other text" => Some(("/mcp_response/result/content/0/text", json!("x"))),
            "other id" => Some(("/mcp_response/id", json!("x"))),
            "other request" => Some(("/request_id", json!("x"))),
            "other responder" => Some(("/responder_id", json!("x"))),
            "other command" => Some(("/command", json!("QUIT"))),
            "new session" if turn == 1 => Some(("/session_id", json!("two"))),
            "bad session" => Some(("/session_id", json!("a b"))),
            "an error" => Some(("/mcp_response/result/isError", json!(true))),
            "untyped error" => Some(("/mcp_response/result/isError", json!(0))),
            "save refused" if turn == 2 => Some(("/mcp_response/result/isError", json!(true))),
            "no answer inside" => Some(("/mcp_response", json!(null))),
            "no structure" => Some(("/mcp_response/result/structuredContent", json!(null))),
            _ => None,
        };
        if let Some((place, value)) = changed {
            *reply.pointer_mut(place).unwrap() = value;
        }
        match odd {
            "two lines" => format!("{reply}\n{reply}\n"),
            "no JSON" => "{\n".into(),
            "a list" => "[]\n".into(),
            "an empty line" => "\n".into(),
            "too long" => "x".repeat(70_000) + "\n",
            "silent" => String::new(),
            _ => format!("{reply}\n"),
        }
        .into_bytes()
    }
    /// Runs the tool while the stand-in answers.
    fn play(&self, odd: &str, tool: Run) -> Outcome<Done> {
        fs::create_dir_all(self.tree.at("states"))?;
        // Open both ways, so that neither end waits for the other to come.
        let open = |name: &str| {
            let mut both = fs::OpenOptions::new();
            both.read(true).write(true).open(self.tree.at(name))
        };
        let (mut request, mut response) = (open("request")?, open("response")?);
        let asked = BufReader::new(request.try_clone()?);
        thread::scope(|scope| {
            scope.spawn(move || {
                let lines = asked.lines().map_while(Result::ok);
                for (turn, line) in lines.take_while(|line| line != "end").enumerate() {
                    let asked: Value = serde_json::from_str(&line).unwrap();
                    // Nobody reads the rest of an answer that is too long.
                    let answer = self.answer(odd, turn, &asked);
                    for part in answer.chunks(4096) {
                        let _ = response.write_all(part);
                    }
                }
            });
            let done = tool.done();
            request.write_all(b"end\n")?;
            done
        })
    }
    fn copies(&self) -> Vec<String> {
        let found = fs::read_dir(self.tree.at("copies/SLUS-00594"));
        let names = found.into_iter().flatten().flatten();
        let mut names: Vec<_> = names
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}
type Outcome<T> = Result<T, Box<dyn std::error::Error>>;

/// `mios-game-catalogue --steam-input-launch` with these arguments, for a person whose home is `home`.
fn steam<S: AsRef<OsStr>>(home: &Path, args: &[S]) -> Run {
    miosd("mios-game-catalogue")
        .args(["--steam-input-launch"])
        .args(args)
        .env("HOME", home)
}

pub(super) const CASES: &[Case] = &[
    ("a Steam shortcut starts RetroArch and nothing else", || {
        let tree = Tree::new();
        let steam_dir = tree.at(".local/share/Steam/steamrt64");
        stand_in(
            &steam_dir,
            "steam-launch-wrapper",
            "#!/bin/sh\nprintf '%s\\n' \"$@\" \"$SteamAppId\" > \"$HOME/started\"\nexit 7\n",
        );
        let steam_dir = steam_dir.display().to_string();
        let line = |text: &str| -> Vec<OsString> {
            let text = text.replace("STEAM", &steam_dir);
            text.split(' ').map(OsString::from).collect()
        };
        // Steam's helpers and the game go on as given, also when its name is not UTF-8.
        let wrapped = "STEAM/steam-launch-wrapper -- STEAM/reaper SteamLaunch AppId=4021 --";
        for start in ["/usr/bin/retroarch", "/usr/bin/retroarch -f"] {
            let mut args = line(&format!("-- {wrapped} {start} -L /cores/a.so"));
            args.push(OsString::from_vec(b"/roms/a b\xff.chd".into()));
            let done = steam(tree.0.path(), &args)
                .env("SteamAppId", "4021")
                .done()?;
            assert_eq!(done.code, 7, "{}", done.err);
            args.push("4021".into());
            let want = args[2..].join(OsStr::new("\n"));
            let started = fs::read(tree.at("started"))?;
            assert_eq!(started.trim_ascii_end(), want.as_encoded_bytes());
            fs::remove_file(tree.at("started"))?;
        }
        // Without them RetroArch itself is started.
        if !Path::new("/usr/bin/retroarch").exists() {
            steam(
                tree.0.path(),
                &line("-- /usr/bin/retroarch -L /a.so /a.chd"),
            )
            .refused("MiOS Steam launch unavailable: No such file")?;
        }
        let usage = "expected --steam-input-launch -- %command%";
        for bad in ["--", "x", "/usr/bin/retroarch -L /a.so /a.chd"] {
            steam(tree.0.path(), &line(bad)).refused(usage)?;
        }
        steam(tree.0.path(), &[""; 0]).refused(usage)?;
        let game = "/usr/bin/retroarch -L /a.so /a.chd";
        for bad in [
            "/bin/sh -L /a.so /a.chd",
            "retroarch -L /a.so /a.chd",
            "/usr/bin/retroarch /a.so /a.chd",
            "/usr/bin/retroarch --libretro /a.so /a.chd",
            "/usr/bin/retroarch -L -v /a.chd",
            "/usr/bin/retroarch -L /a.so --appendconfig",
            "/usr/bin/retroarch -L /a.so ",
            "/usr/bin/retroarch -v -L /a.so /a.chd",
            "/usr/bin/retroarch -f -L /a.so /a.chd /b",
            &wrapped.replace("4021", ""),
            &format!("{} {game}", wrapped.replace("4021", "")),
            &format!("{} {game}", wrapped.replace("4021", "40x")),
            &format!("{} {game}", wrapped.replace("4021", "12345678901")),
            &format!("{} {game}", wrapped.replace("STEAM/reaper", "/bin/reaper")),
            &format!("{} {game}", wrapped.replace("STEAM/r", "STEAM//r")),
            &format!("{} {game}", wrapped.replace("STEAM/steam", "/tmp/steam")),
            &format!("{} {game}", wrapped.replace("SteamLaunch", "Other")),
            &format!("{wrapped} /bin/sh -L /a.so /a.chd"),
            &format!("{wrapped} {wrapped} {game}"),
        ] {
            steam(tree.0.path(), &line(&format!("-- {bad}")))
                .refused("expected the managed RetroArch command")
                .map_err(|e| format!("{bad}: {e}"))?;
        }
        assert!(!tree.at("started").exists());
        Ok(())
    }),
    (
        "a game is one entry, whatever its discs and records",
        || {
            let tree = Tree::new();
            let two =
                json!({"disc": 2, "rel_path": "psx/Solid (Disc 2).chd", "serial": " slus-00594 "});
            let other = json!({"platform": "PS2", "serial": "SLES-1", "title": "Other", "rel_path": "ps2/o.iso"});
            let records = json!([
                record(two),
                record(json!({})),
                record(json!({})),
                record(other)
            ]);
            let found = catalogue(&tree, LIBRARY, &records.to_string()).ok()?;
            assert_eq!(
                serde_json::from_str::<Value>(&found)?,
                json!([
                    {
                        "game_id": "ps2:SLES-1", "title": "Other", "platform": "ps2", "serial": "SLES-1",
                        "core": "/usr/lib64/libretro/pcsx2_libretro.so",
                        "discs": [{"disc": 1, "rel_path": "ps2/o.iso"}],
                    },
                    {
                        "game_id": "psx:SLUS-00594", "title": "Solid", "platform": "psx", "serial": "SLUS-00594",
                        "core": "/usr/lib64/libretro/swanstation_libretro.so",
                        "discs": [
                            {"disc": 1, "rel_path": "psx/Solid (Disc 1).chd"},
                            {"disc": 2, "rel_path": "psx/Solid (Disc 2).chd"},
                        ],
                    },
                ])
            );
            Ok(())
        },
    ),
    ("a record with something wrong is refused", || {
        let tree = Tree::new();
        for [set, why] in rows(
            r#"
            {"verified": null} | unverified ROM record refused
            {"verified": 1} | unverified ROM record refused
            {"platform": "ps3"} | untrusted or unknown platform 'ps3'
            {"platform": 7} | invalid platform: 7
            {"serial": "ab"} | unverified or malformed ROM serial: 'ab'
            {"serial": null} | unverified or malformed ROM serial
            {"disc": 0} | invalid disc number: 0
            {"disc": true} | invalid disc number: True
            {"disc": 1.0} | invalid disc number: 1.0
            {"title": "  "} | invalid title metadata
            {"title": "a\u0001b"} | invalid title metadata
            {"title": 1} | invalid title: 1
            {"rel_path": null} | external URL or empty ROM path refused
            {"rel_path": "http://host/a"} | external URL or empty ROM path refused
            {"rel_path": " a"} | noncanonical ROM path whitespace refused
            {"rel_path": "a\u007f"} | control characters in ROM path refused
            {"rel_path": "a$b"} | shell metacharacters in ROM path refused
            {"rel_path": "/a"} | absolute or traversing ROM path refused
            {"rel_path": "a/../../b"} | absolute or traversing ROM path refused
            {"rel_path": "a//b"} | noncanonical ROM path refused
            {"rel_path": 5} | invalid ROM path: 5
            {"Exec-Path": 1} | metadata-driven field 'Exec-Path' refused
            {"notes": [{"ＣＭＤ": 1}]} | metadata-driven field 'ＣＭＤ' refused
            {"pat\u1e96": 1} | metadata-driven field 'patẖ' refused
            {"core": "/a.so"} | metadata-driven field 'core' refused
            {"Mount_Point": "/a"} | metadata-driven field 'Mount_Point' refused"#,
        ) {
            let records = json!([record(serde_json::from_str(set)?)]);
            let why = why.trim();
            let done = catalogue(&tree, LIBRARY, &records.to_string());
            done.refused(why).map_err(|e| format!("{set}: {e}"))?;
        }
        // Words that only look like one of those, and a record that says nothing of its disc.
        let fine =
            record(json!({"amount": 1, "remount": 1, "score": {"programs": 2}, "disc": null}));
        catalogue(&tree, LIBRARY, &json!([fine]).to_string()).ok()?;
        Ok(())
    }),
    ("records that disagree are refused", || {
        let tree = Tree::new();
        for [set, why] in rows(
            r#"
            {"title": "Liquid"} | conflicting verified titles for psx:SLUS-00594: 'Solid' and 'Liquid'
            {"rel_path": "b"} | conflicting ROM paths for psx:SLUS-00594 disc 1
            {"disc": 2} | has conflicting title/disc identities: psx:SLUS-00594 disc 1 and psx:SLUS-00594 disc 2
            {"serial": "SLUS-2"} | has conflicting title/disc identities: psx:SLUS-00594 disc 1 and psx:SLUS-2 disc 1"#,
        ) {
            let other = record(serde_json::from_str(set)?);
            let records = json!([record(json!({})), other]).to_string();
            catalogue(&tree, LIBRARY, &records).refused(why.trim())?;
        }
        let twice = r#"[{"verified": false, "verified": true}]"#;
        catalogue(&tree, LIBRARY, twice)
            .refused("duplicate JSON object key refused: 'verified'")?;
        catalogue(&tree, LIBRARY, "[1]").refused("ROM record must be an object")?;
        Ok(())
    }),
    ("library settings that open a way out are refused", || {
        let tree = Tree::new();
        for [from, to, why] in rows(
            r#"
            gaming.catalogue | gaming.other | missing [gaming.catalogue]
            copy_per_device = false | copy_per_device = true | copy_per_device must be false
            allow_external_acquisition = false | | allow_external_acquisition must be false
            control_socket_public = false | control_socket_public = 0 | control_socket_public must be false
            "/usr/bin/retroarch" | "retroarch" | launcher_bin must be an absolute
            "/usr/bin/retroarch" | "/a\tb" | launcher_bin contains control characters
            psx = | PSX = | invalid trusted core platform: 'PSX'
            "/usr/lib64/libretro/swan | "swan | trusted core for 'psx' must be an absolute path
            "/usr/lib64/libretro/swan | "/\u0001 | trusted core for 'psx' contains control characters"#,
        ) {
            let settings = LIBRARY.replace(from.trim(), to.trim());
            assert_ne!(settings, LIBRARY, "{from}");
            let done = catalogue(&tree, &settings, "[]").refused(why.trim());
            done.map_err(|e| format!("{to}: {e}"))?;
        }
        Ok(())
    }),
    (
        "the launch command stays inside the mounted library",
        || {
            let tree = Tree::new();
            write(&tree.at("games/psx/Solid (Disc 1).chd"), "x");
            symlink("/etc/passwd", tree.at("games/psx/out"))?;
            symlink("Solid (Disc 1).chd", tree.at("games/psx/in"))?;
            let launch = |path: &str, args: &[&str]| {
                let records = json!([record(json!({"rel_path": path}))]).to_string();
                catalogue(&tree, LIBRARY, &records)
                    .args(["--mount-root"])
                    .args([tree.at("games")])
                    .args(["--launch-id", "psx:SLUS-00594"])
                    .args(args)
            };
            let real = tree
                .at("games")
                .canonicalize()?
                .join("psx/Solid (Disc 1).chd");
            for (path, args, backend) in [
                ("psx/Solid (Disc 1).chd", &[][..], "smb"),
                ("psx/in", &["--backend=nfs"], "nfs"),
            ] {
                let said: Value = serde_json::from_str(&launch(path, args).ok()?)?;
                let core = "/usr/lib64/libretro/swanstation_libretro.so";
                assert_eq!(
                    said,
                    json!({
                        "game_id": "psx:SLUS-00594", "title": "Solid", "disc": 1, "backend": backend,
                        "relative_path": path, "argv": ["/usr/bin/retroarch", "-L", core, real],
                    })
                );
            }
            for (path, args, why) in [
                ("psx/out", &[][..], "resolved ROM path escapes mount root"),
                (
                    "a",
                    &["--backend", "ftp"],
                    "unsupported storage backend 'ftp'",
                ),
                ("a", &["--disc", "2"], "disc 2 not found"),
                ("a", &["--disc", "0"], "invalid disc number: 0"),
                (
                    "a",
                    &["--launch-id", "psx:NONE"],
                    "unknown game_id: psx:NONE",
                ),
                ("a", &["--copy"], "unrecognized arguments: --copy"),
            ] {
                launch(path, args).refused(why)?;
            }
            Ok(())
        },
    ),
    (
        "the shipped state copies are off and go through no network",
        || {
            let own = setting(&["ps5", "retroarch", "savestate"]);
            assert_eq!(own["enabled"].as_bool(), Some(false));
            assert_eq!(own["allow_network_cmd"].as_bool(), Some(false));
            let config = repo().join("usr/share/mios/mios.toml");
            let tool = miosd("retroarch_savestate.py")
                .args(["--config"])
                .args([config]);
            let done = tool.args(["--once"]).done()?;
            assert_eq!((done.code, &*done.out), (0, ""));
            has(&done.err, &["retroarch-savestate: disabled by SSOT"])
        },
    ),
    ("a state copy is private and replaces the oldest", || {
        let mut player = Player::new();
        player.set("max_snapshots = 2");
        for (name, age) in [
            ("snap-1.state", "300"),
            ("snap-2.state", "200"),
            ("notes", "900"),
        ] {
            let path = player.tree.at("copies/SLUS-00594").join(name);
            write(&path, name);
            let ago = format!("{age} seconds ago");
            run("touch").args(["-d", &ago]).args([path]).ok()?;
        }
        for folder in ["copies", "copies/SLUS-00594"] {
            fs::set_permissions(player.tree.at(folder), fs::Permissions::from_mode(0o700))?;
        }
        let done = player.play("", player.tool())?;
        assert_eq!(done.code, 0, "{}", done.err);
        let path = std::path::Path::new(done.out.trim());
        assert_eq!(fs::read_to_string(path)?, "state");
        assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
        let new = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(player.copies(), ["notes", new, "snap-2.state"]);
        Ok(())
    }),
    ("an answer that does not fit leaves no copy", || {
        let table = rows(
            "
            paused | content is not active (RetroArch status is PAUSED)
            closed while saving | content is not active (RetroArch status is CONTENTLESS)
            another core | core lacks declared save-state support: mystery
            another game | content or trusted session changed before state save
            climbing name | RetroArch game_id is missing or unsafe
            memory card | points at a memory card
            relative state | RetroArch state_path is invalid
            busy | RetroArch reports an active operation
            other status | status does not match the upstream MCP session
            other text | status text and structured session identity disagree
            other id | mismatched JSON-RPC identity
            other request | trusted responder identity or request ID mismatch
            other responder | trusted responder identity or request ID mismatch
            other command | reply is for another command
            new session | changed RetroArch session during capture
            bad session | omitted its RetroArch session ID
            an error | RetroArch GET_STATUS failed
            untyped error | missing a typed tool result
            save refused | rejected or did not confirm STATE save 99
            no answer inside | omitted the upstream MCP response
            no structure | omitted structured state/system/content identity
            nothing written | fresh state file is unavailable
            empty state | produced an empty or non-regular state
            linked state | state file is stale after save-state command
            two lines | trailing data
            no JSON | reply is malformed
            a list | response is not a JSON object
            an empty line | reply is empty
            too long | exceeds the size limit",
        );
        for [odd, why] in table {
            let player = Player::new();
            let done = player.play(odd.trim(), player.tool())?;
            assert_eq!((done.code, &*done.out), (1, ""), "{odd}: {}", done.err);
            has(&done.err, &[why.trim()]).map_err(|e| format!("{odd}: {e}"))?;
            assert!(player.copies().is_empty(), "{odd}");
        }
        Ok(())
    }),
    ("a state is not copied from or to an unsafe place", || {
        fn mode(player: &Player, name: &str, mode: u32) {
            fs::set_permissions(player.tree.at(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        type Odd = (&'static str, fn(&mut Player), &'static str);
        let odd: &[Odd] = &[
            (
                "open request",
                |p| mode(p, "request", 0o622),
                "request FIFO is not private",
            ),
            (
                "open response",
                |p| mode(p, "response", 0o644),
                "response FIFO is not private",
            ),
            (
                "no FIFO",
                |p| {
                    p.tree.put("plain", "");
                    mode(p, "plain", 0o600);
                    let path = p.tree.at("plain").display().to_string();
                    p.set(&format!("response_fifo = {path:?}"));
                },
                "not a FIFO",
            ),
            (
                "open folder",
                |p| {
                    p.tree.put("copies/x", "");
                    mode(p, "copies", 0o755);
                },
                "must be a private directory owned by the current account",
            ),
            (
                "linked folder",
                |p| {
                    fs::create_dir(p.tree.at("real")).unwrap();
                    symlink("real", p.tree.at("copies")).unwrap();
                },
                "snapshot directory is unavailable or unsafe",
            ),
            (
                "same folder",
                |p| {
                    p.tree.put("states/x", "");
                    mode(p, "states", 0o700);
                    let path = p.tree.at("states").display().to_string();
                    p.set(&format!("snapshot_dir = {path:?}"));
                },
                "overlaps the rolling snapshot directory",
            ),
            (
                "busy emulator",
                |p| p.tree.put("busy", ""),
                "operation lock is active",
            ),
            (
                "network",
                |p| {
                    p.tree.put(
                        "retroarch.cfg",
                        "a = 1\n Network_Cmd_Enable = \"true\" # x\n",
                    )
                },
                "network_cmd_enable=true is forbidden",
            ),
            (
                "network asked",
                |p| p.set("allow_network_cmd = true"),
                "network command interface is forbidden",
            ),
            (
                "no responder",
                |p| p.set("transport = \"mcp-stdio\"\ntrusted_responder_id = \"\""),
                "an explicit trusted responder is required",
            ),
            (
                "bad responder",
                |p| p.set("trusted_responder_id = \"a b\""),
                "trusted responder ID is invalid",
            ),
        ];
        for (name, change, why) in odd {
            let mut player = Player::new();
            change(&mut player);
            let done = player.play("", player.tool())?;
            assert_eq!((done.code, &*done.out), (1, ""), "{name}: {}", done.err);
            has(&done.err, &[why]).map_err(|e| format!("{name}: {e}"))?;
            assert!(player.copies().is_empty(), "{name}");
        }
        Ok(())
    }),
    ("state copy settings that make no sense are refused", || {
        for [line, why] in rows(
            r#"
            enabled = 1 | savestate enabled must be a boolean
            transport = "network" | transport must be mcp-stdio or trusted-fifo
            trusted_responder_id = 5 | trusted_responder_id must be a string
            trusted_responder_id = " " | requires trusted_responder_id
            transport = "mcp-stdio" | cannot also name a trusted FIFO adapter
            interval_s = 29 | interval_s must be an integer from 30 through 86400
            interval_s = 30.0 | interval_s must be an integer from 30 through 86400
            max_snapshots = 0 | max_snapshots must be an integer from 1 through 64
            max_snapshots = 65 | max_snapshots must be an integer from 1 through 64
            auto_slot = 1000 | auto_slot must be an integer from 0 through 999
            auto_slot = true | auto_slot must be an integer from 0 through 999"#,
        ) {
            let mut player = Player::new();
            player.set(line.trim());
            player.tool().refused(why.trim())?;
        }
        let mut player = Player::new();
        player.settings.remove("auto_slot");
        player.tool().refused("has missing required settings")?;
        player
            .tool()
            .args(["--once", "--watch"])
            .refused("not allowed with argument --once")?;
        Ok(())
    }),
    (
        "the watch waits for a game and ends when it is told to",
        || {
            // Told while it waits for the next round, and while it waits for an answer.
            for odd in ["", "paused", "silent"] {
                let player = Player::new();
                // `timeout` passes the end on as SIGTERM, and then reports the tool's own exit code.
                let tool = player.tool();
                let config = player.tree.at("mios.toml");
                drop(tool);
                let tool = run("timeout")
                    .args(["--preserve-status", "3", "bash", "tools/lib/miosd.sh"])
                    .args(["retroarch_savestate.py", "--watch", "--config"])
                    .args([config]);
                let start = Instant::now();
                let done = player.play(odd, tool)?;
                assert!(start.elapsed() < Duration::from_secs(8), "{odd}");
                assert_eq!((done.code, &*done.err), (0, ""), "{odd}");
                assert_eq!(player.copies().len(), usize::from(odd.is_empty()), "{odd}");
            }
            Ok(())
        },
    ),
    ("the launch plan needs a library the settings trust", || {
        let entry = r#"{"game_id": "psx:SLUS-00594"}"#;
        for (args, code, why) in [
            (
                &[][..],
                2,
                "usage: retroarch_vault.py <launch-plan|pip-rules>",
            ),
            (&["launch-plan"], 2, "--entry-json <"),
            (
                &["launch-plan", "--entry-json", entry, "--disc"],
                2,
                "--entry-json <",
            ),
            (
                &["launch-plan", "--entry-json", entry, "--exec", "sh"],
                2,
                "--entry-json <",
            ),
            (
                &["launch-plan", "--entry-json", entry, "--disc", "x"],
                1,
                "invalid selected disc: 'x'",
            ),
            (
                &["launch-plan", "--entry-json", "{"],
                1,
                "invalid verified title JSON",
            ),
            (
                &["launch-plan", "--entry-json", "{}"],
                1,
                "one catalogue title result",
            ),
        ] {
            let done = miosd("retroarch_vault.py").args(args).done()?;
            assert_eq!(
                (done.code, &*done.out),
                (code, ""),
                "{args:?}: {}",
                done.err
            );
            has(&done.err, &[why])?;
        }
        Ok(())
    }),
];
