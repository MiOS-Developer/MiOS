// AI-hint: Runs the built mios-controls on the shipped settings with a private user tier: what a draft may change, apply and restore, import and export, the device views, and the editor in a private tmux server.
// AI-related: tools/native/mios-controls/src/main.rs, src/mios-rs/mios-gate/src/keybinds.rs, usr/share/mios/mios.toml [keybindings.global]
use serde_json::Value as Json;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
const FOREIGN: &str = "# notes\n[identity]\nuser_password = \"a-test-secret\"\n";

struct Editor {
    dir: tempfile::TempDir,
    user: PathBuf,
}
#[derive(Debug)]
struct Done {
    code: i32,
    out: String,
    err: String,
}

impl Editor {
    /// An editor whose user tier is this text; none for "".
    fn new(tier: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("cfg/mios.toml");
        let editor = Editor { dir, user };
        fs::create_dir(editor.file("cfg")).unwrap();
        if !tier.is_empty() {
            fs::write(&editor.user, tier).unwrap();
            fs::set_permissions(&editor.user, fs::Permissions::from_mode(0o600)).unwrap();
        }
        // The editor must not grab a real controller of this machine.
        let pads = "[desktop.controls]\npad_names = [\"mios-input-fixture-no-such-pad\"]\n";
        fs::create_dir(editor.file("host.d")).unwrap();
        fs::write(editor.file("host.d/99-pads.toml"), pads).unwrap();
        // This checkout, with a /var of its own for the kept versions of a replaced tier.
        fs::create_dir(editor.file("root")).unwrap();
        for tree in ["etc", "usr"] {
            let from = Path::new(REPO).join(tree);
            std::os::unix::fs::symlink(from, editor.file("root").join(tree)).unwrap();
        }
        editor
    }
    fn file(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn command(&self, program: &str) -> Command {
        // `cargo test --workspace` builds mios-gen next to the editor.
        let mios_gen = std::env::var_os("MIOS_GEN").map_or_else(
            || Path::new(env!("CARGO_BIN_EXE_mios-controls")).with_file_name("mios-gen"),
            PathBuf::from,
        );
        assert!(mios_gen.is_file(), "first: cargo build -p mios-gen");
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.dir.path())
            .env("LC_ALL", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .env("TMUX_TMPDIR", self.dir.path())
            .env("MIOS_GEN", mios_gen)
            .env("MIOS_USER_TOML", &self.user)
            .env("MIOS_USER_TOML_D", self.file("none.d"))
            .env("MIOS_HOST_TOML_D", self.file("host.d"));
        command
    }
    fn run_with(&self, root: &Path, env: &[(&str, &str)], args: &[&str]) -> Done {
        let mut command = self.command(env!("CARGO_BIN_EXE_mios-controls"));
        command.envs(env.iter().copied()).arg("--root").arg(root);
        done(command.args(args))
    }
    fn run(&self, args: &str) -> Done {
        let args: Vec<_> = args.split(' ').collect();
        self.run_with(&self.file("root"), &[], &args)
    }
    fn json(&self, args: &str) -> Json {
        self.json_with(0, args)
    }
    fn json_with(&self, code: i32, args: &str) -> Json {
        let done = self.run(&format!("{args} --json"));
        assert_eq!(done.code, code, "{args}: {done:?}");
        serde_json::from_str(&done.out).unwrap_or_else(|e| panic!("{args}: {e} {done:?}"))
    }
    fn tier(&self) -> toml::Value {
        fs::read_to_string(&self.user).unwrap().parse().unwrap()
    }
}

fn done(command: &mut Command) -> Done {
    let out = command.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    Done {
        code: out.status.code().unwrap(),
        out: text(out.stdout),
        err: text(out.stderr),
    }
}

fn private(path: &Path) {
    let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{}", path.display());
}

fn system_layer(tier: &toml::Value) -> &toml::Value {
    &tier["keybindings"]["global"]["controller"]["system_layer"]
}

#[test]
fn a_draft_is_written_only_when_it_adds_no_finding() {
    let editor = Editor::new("");
    let row = |action| {
        format!("[[keybindings.global.bindings]]\nid = \"vt-x\"\ntier = 1\nchord = \"SUPER+CTRL+F3\"\naction = \"{action}\"\ncontexts = [\"console\"]\n")
    };
    for (name, text) in [
        ("identity.toml", "[identity]\nuser_password = \"x\"\n"),
        (
            "bypass.toml",
            "[keybindings.global]\nbypass_mod = \"ALT\"\n",
        ),
        ("console.toml", &row("hypr:killactive")),
        ("tmux.toml", &row("tmux:menu")),
    ] {
        fs::write(editor.file(name), text).unwrap();
    }
    let import = |name| format!("import {}", editor.file(name).display());

    for (args, code, said) in [
        ("set terminal --chord SUPER+c", 1, &["NEW FINDING: collision chord SUPER+c", "[hyprland.lua]"][..]),
        // A row that a generator realizes, on a chord the compositor already uses.
        ("set session-scale-up --chord SUPER+J --passthrough vm-passthrough", 2, &["session-scale-up: chord SUPER+j is already bound by the compositor"]),
        ("set screenshot-region --chord SUPER+J --passthrough vm-passthrough", 2, &["screenshot-region: chord SUPER+j is already bound by the compositor"]),
        // The command on that chord only mentions the program.
        ("set session-scale-up --action exec:alacritty --chord CTRL+ALT+SHIFT+m --passthrough vm-passthrough", 2, &["session-scale-up: chord", "(not exec:alacritty)"]),
        ("set session-scale-up --action exec:mios-terminal --chord CTRL+ALT+SHIFT+a --passthrough vm-passthrough", 2, &["session-scale-up: chord", "(not exec:mios-terminal)"]),
        ("set session-scale-up --action exec:quickshell --chord SUPER+R --passthrough vm-passthrough", 2, &["session-scale-up: chord", "(not exec:quickshell)"]),
        ("set session-scale-up --action exec:env --chord SUPER+Q --passthrough vm-passthrough", 2, &["session-scale-up: chord", "(not exec:env)"]),
        ("add steal-ctrl-c --chord CTRL+c --action exec:true --contexts terminal", 1, &["reserved terminal chord"]),
        ("pad BTN_MODE hypr:togglefloating", 1, &["modifier"]),
        ("pad BTN_BOGUS hypr:togglefloating", 1, &["unknown controller button"]),
        ("rebind global:screenshot-region --to SUPER+c", 1, &["NEW FINDING: collision chord SUPER+c"]),
        ("rebind global:terminal --to SUPER+F9", 2, &["cannot move"]),
        ("rebind tmux:x --to key:F7", 2, &["tmux-os cannot bind F7"]),
        ("rebind tmux:x --to key:k", 1, &["the tmux-os keys do not project"]),
        (&import("identity.toml"), 2, &["import may carry only the editable binding map", "not identity"]),
        (&import("bypass.toml"), 2, &["import may carry only the editable binding map"]),
        (&import("console.toml"), 1, &["cannot run on the console"]),
    ] {
        let done = editor.run(&format!("{args} --apply"));
        assert_eq!(done.code, code, "{args}: {done:?}");
        for text in said {
            assert!((done.out.clone() + &done.err).contains(text), "{args}: {text}: {done:?}");
        }
        assert!(!editor.user.exists(), "{args} was written");
    }

    for (args, said) in [
        ("check", "0 finding(s)"),
        ("conflicts", ""),
        ("set terminal --chord SUPER+F8", "dry run"),
        ("set session-scale-up --action exec:alacritty --chord CTRL+ALT+SHIFT+F9 --passthrough vm-passthrough", "dry run"),
        ("pad BTN_WEST exec:foot", "dry run"),
        ("rebind guide:BTN_NORTH --to pad:BTN_WEST", "swapped"),
        ("rebind guide:BTN_NORTH --to pad:BTN_WEST", "0 finding(s)"),
        ("rebind room:BTN_EAST --to pad:BTN_TR", "BTN_TR = \"hypr:hypr3d:cancel\""),
        ("rebind global:screenshot-region --to SUPER+F9", "dry run"),
    ] {
        let done = editor.run(args);
        assert!(done.code == 0 && done.out.contains(said), "{args}: {done:?}");
        assert!(!editor.user.exists(), "{args} was written");
    }
    let done = editor.run(&import("tmux.toml"));
    assert!(!done.out.contains("cannot run on the console"), "{done:?}");
}

#[test]
fn apply_import_and_restore_keep_the_other_tables() {
    let editor = Editor::new(FOREIGN);
    let backup = editor.file("cfg/mios.toml.controls-backup");
    let apply = |args: &str, said: &str| {
        let done = editor.run(&format!("{args} --apply"));
        assert!(
            done.code == 0 && done.out.contains(said),
            "{args}: {done:?}"
        );
        assert!(!format!("{done:?}").contains("a-test-secret"), "{args}");
    };
    let chord = |bindings: &Json| {
        let rows = bindings.as_array().unwrap();
        rows.iter().find(|row| row["id"] == "terminal").unwrap()["chord"].clone()
    };

    let before = fs::metadata(&editor.user).unwrap().modified().unwrap();
    apply("restore-defaults", "no change to apply");
    assert_eq!(
        fs::metadata(&editor.user).unwrap().modified().unwrap(),
        before
    );

    apply("set terminal --chord SUPER+F8", "applied to");
    assert!(fs::read_to_string(&editor.user)
        .unwrap()
        .starts_with(FOREIGN));
    assert_eq!(fs::read_to_string(&backup).unwrap(), FOREIGN);
    private(&editor.user);
    private(&backup);
    let written = serde_json::to_value(editor.tier()).unwrap();
    assert_eq!(
        chord(&written["keybindings"]["global"]["bindings"]),
        "SUPER+F8"
    );
    let listed = editor.json("list");
    assert_eq!(chord(&listed["bindings"]), "SUPER+F8");
    assert!(!listed.to_string().contains("a-test-secret"));

    apply("restore-defaults", "applied to");
    assert_eq!(
        fs::read_to_string(&editor.user).unwrap().trim_end(),
        FOREIGN.trim_end()
    );

    apply("rebind guide:BTN_NORTH --to pad:BTN_WEST", "applied to");
    assert_eq!(
        system_layer(&editor.tier())["BTN_WEST"].as_str(),
        Some("mios:launch-browser")
    );
    private(&editor.user);

    apply("restore-defaults", "applied to");
    let map = editor.file("map.toml");
    fs::write(
        &map,
        "[keybindings.global.controller.system_layer]\nBTN_WEST = \"exec:foot\"\n",
    )
    .unwrap();
    apply(&format!("import {}", map.display()), "applied to");
    assert_eq!(
        system_layer(&editor.tier()).to_string(),
        "{ BTN_WEST = \"exec:foot\" }"
    );
    assert!(fs::read_to_string(&editor.user)
        .unwrap()
        .starts_with(FOREIGN));
}

#[test]
fn export_carries_the_binding_map_alone() {
    let editor = Editor::new(FOREIGN);
    let map = editor.file("map.toml");
    let export = format!("export {}", map.display());
    assert_eq!(editor.run(&export).code, 0);
    private(&map);
    let text = fs::read_to_string(&map).unwrap();
    let exported: toml::Table = text.parse().unwrap();
    assert_eq!(
        exported.keys().collect::<Vec<_>>(),
        ["keybindings", "desktop"]
    );
    for (name, table) in exported["desktop"].as_table().unwrap() {
        assert!(
            ["hyprland", "screenshot", "shaderglass"].contains(&&**name),
            "{name}"
        );
        assert_eq!(
            table.as_table().unwrap().keys().collect::<Vec<_>>(),
            ["bindings"],
            "{name}"
        );
    }
    let again = editor.run(&export);
    assert!(again.code == 2 && again.err.contains("exists"), "{again:?}");
    assert_eq!(fs::read_to_string(&map).unwrap(), text);
}

#[test]
fn the_controller_maps_of_the_user_and_of_another_root_are_read() {
    let vendor = fs::read_to_string(format!("{REPO}/usr/share/mios/mios.toml")).unwrap();
    let settings: toml::Value = vendor.parse().unwrap();
    let inputs = "BTN_EAST BTN_WEST BTN_DPAD_UP BTN_DPAD_DOWN BTN_DPAD_LEFT BTN_DPAD_RIGHT LS_UP LS_DOWN LS_LEFT LS_RIGHT RS_UP RS_DOWN RS_LEFT RS_RIGHT BTN_TL2 BTN_TR2 BTN_SELECT BTN_MODE BTN_THUMBL BTN_THUMBR";
    let nav = |profile: &str, south: &str, skip: &str| {
        let rows = inputs.split(' ').filter(|input| *input != skip);
        let rows: String = rows.map(|input| format!("{input} = \"none\"\n")).collect();
        let table = "[keybindings.global.controller.nav";
        format!("{table}]\nenabled = true\n{table}.contexts]\ndesktop-2d = \"{profile}\"\n{table}.{profile}]\nBTN_SOUTH = \"{south}\"\n{rows}")
    };
    let down = "hypr:movefocus down";
    let launcher = |keys| format!("[desktop.hyprland]\nlauncher_keys = {keys}\n");
    // The shipped settings fill a gap in their own profile, not in one that only the user has.
    for (tier, code, said) in [
        (nav("desktop", down, ""), 0, "0 finding(s)"),
        (
            nav("desktop", "bogus", ""),
            1,
            "BTN_SOUTH: action \"bogus\" must be <namespace>:<verb>",
        ),
        (nav("mine", down, ""), 0, "0 finding(s)"),
        (
            nav("mine", down, "BTN_EAST"),
            1,
            "desktop-2d (mine): BTN_EAST unmapped",
        ),
        // The Dock's row declares SUPER+Space and SUPER+r; a launcher key beside them is a second source.
        (launcher("[\"SPACE\", \"R\"]"), 0, "0 finding(s)"),
        (
            launcher("[\"SPACE\", \"D\"]"),
            1,
            "FINDING: desktop.hyprland.launcher_keys: \"SUPER + D\" binds SUPER+d for the app-drawer row",
        ),
    ] {
        let done = Editor::new(&tier).run("check");
        assert!(
            done.code == code && done.out.contains(said),
            "{said}: {done:?}"
        );
    }

    // A user may unbind the Guide tap: the Dock rule binds the shipped settings, and the stale column is a note.
    let unbound = Editor::new(&nav("desktop", down, ""));
    let said = unbound.run("check").out;
    assert!(
        said.contains("NOTE: app-drawer: controller \"guide:tap\" but the Guide tap"),
        "{said}"
    );
    assert!(
        !said.contains("FINDING:") && !said.contains("must be the Dock action"),
        "{said}"
    );
    let listed = unbound.json("list");
    assert_eq!(listed["nav"]["desktop"]["BTN_SOUTH"], down);
    assert!(
        listed["room"].is_object()
            && listed["hypr3d"].is_object()
            && listed["mode_override_chord"].is_array()
    );
    let shipped = &settings["desktop"]["hyprland"]["hypr3d"]["controller"]["toggle_chord"];
    assert_eq!(
        listed["toggle_chord"],
        serde_json::to_value(shipped).unwrap()
    );

    // The session's own settings must not replace those of --root.
    let editor = Editor::new("");
    let chord = "toggle_chord = [\"BTN_THUMBL\", \"BTN_THUMBR\"]";
    assert!(vendor.contains(chord));
    let root = editor.file("other");
    fs::create_dir_all(root.join("usr/share/mios")).unwrap();
    let moved = vendor.replacen(chord, "toggle_chord = [\"BTN_TL\", \"BTN_TR\"]", 1);
    fs::write(root.join("usr/share/mios/mios.toml"), moved).unwrap();
    let session = format!("{REPO}/usr/share/mios/mios.toml");
    let env = [("MIOS_TOML", &*session), ("MIOS_VENDOR_TOML", &session)];
    let done = editor.run_with(&root, &env, &["list", "--json"]);
    let listed: Json = serde_json::from_str(&done.out).unwrap();
    assert_eq!(
        listed["toggle_chord"],
        serde_json::json!(["BTN_TL", "BTN_TR"])
    );
}

#[test]
fn drawings_uses_search_conflicts_and_devices() {
    let editor = Editor::new("");
    let layout = |term: &str, args: &str| {
        let args: Vec<_> = ["layout"].into_iter().chain(args.split(' ')).collect();
        let done = editor.run_with(&editor.file("root"), &[("TERM", term)], &args);
        assert_eq!(done.code, 0, "{args:?}: {done:?}");
        done.out
    };
    let has = |out: &str, wanted: &str| {
        for text in wanted.split(' ') {
            assert!(out.contains(text), "{text}:\n{out}");
        }
    };
    for view in ["keyboard", "mouse", "controller", "bindings", "devices"] {
        for (width, height) in [(160, 45), (100, 30), (80, 25), (60, 20)] {
            let out = layout(
                "xterm",
                &format!("{view} --width {width} --height {height}"),
            );
            has(&out, "MiOS Controls");
            assert!(
                out.lines().all(|line| line.chars().count() <= width),
                "{view} {width}:\n{out}"
            );
        }
        // The Linux console font has single box lines and no other shapes.
        let out = layout("linux", &format!("{view} --width 100 --height 40"));
        let odd = |c: &char| {
            !c.is_ascii() && (!('\u{2500}'..'\u{2580}').contains(c) || "╭═║".contains(*c))
        };
        assert_eq!(out.chars().find(odd), None, "{view}:\n{out}");
    }
    let keys = layout(
        "xterm",
        "keyboard --select key:c --layer SUPER --width 160 --height 45",
    );
    has(
        &keys,
        "Esc F12 Bksp Tab Caps Enter Shift Ctrl Super Space PgUp hypr:killactive",
    );
    assert!(keys.contains("key c ("), "{keys}");
    assert!(layout("xterm", "keyboard --glyphs ascii").is_ascii());
    has(
        &layout("xterm", "mouse --width 120 --height 40"),
        "Left Right Mid Side Extra Fwd Back",
    );
    let pad = |term, family| {
        layout(
            term,
            &format!("controller --width 160 --height 45 --family {family}"),
        )
    };
    has(
        &pad("xterm", "xbox --glyphs unicode"),
        "LB RB LT RT View Menu Xbox LS RS",
    );
    has(
        &pad("xterm", "playstation --glyphs unicode"),
        "✕ ○ □ △ L1 R2 Options PS",
    );
    has(&pad("xterm", "generic --glyphs unicode"), "Guide");
    let console = pad("linux", "playstation");
    assert!(
        console.contains("Tri") && !console.contains('✕'),
        "{console}"
    );

    let uses = editor.json("uses pad:BTN_EAST");
    let mut sources: Vec<_> = uses
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["source"].as_str().unwrap())
        .collect();
    sources.sort_unstable();
    sources.dedup();
    assert_eq!(sources, ["fixed", "guide", "room"], "{uses}");
    let room = |one: &Json| one["source"] == "room" && one["action"] == "hypr:hypr3d:cancel";
    assert!(uses.as_array().unwrap().iter().any(room), "{uses}");
    has(&editor.run("uses key:x").out, "tmux-os");
    has(&editor.run("uses key:return").out, "SUPER+Return");
    let unknown = editor.run("uses bogus:thing");
    assert!(
        unknown.code == 2 && unknown.err.contains("bogus"),
        "{unknown:?}"
    );

    let found = editor.json("search screenshot");
    assert!(!found.as_array().unwrap().is_empty());
    for one in found.as_array().unwrap() {
        assert!(
            one.to_string().to_lowercase().contains("screenshot"),
            "{one}"
        );
    }
    assert_eq!(
        editor.json("search no-such-action-anywhere"),
        serde_json::json!([])
    );

    let devices = editor.json("devices");
    if !devices.as_array().unwrap().is_empty() {
        assert_eq!(editor.run("profile 0").code, 0);
    }
    let absent = editor.run("profile no-such-device-name");
    assert!(
        absent.code == 2 && absent.err.contains("no device"),
        "{absent:?}"
    );
    assert!(!editor.user.exists(), "looking writes nothing");

    let editor = Editor::new("[desktop.screenshot]\nbindings = [ { key = \"SUPER + C\", args = \"region\", label = \"Shot\" } ]\n");
    let conflicts = editor.json_with(1, "conflicts");
    let on_c = |one: &Json| one["conflict"] == true && one["input"] == "key:c";
    assert!(
        conflicts.as_array().unwrap().iter().any(on_c),
        "{conflicts}"
    );
    let drawn = editor.run("layout keyboard --layer SUPER --select key:c --width 160 --height 45");
    has(&drawn.out.replace('│', ""), "!desktop");
}

/// The editor in its own tmux server, never the operator's.
#[test]
fn the_editor_navigates_rebinds_undoes_and_quits() {
    if Command::new("tmux").arg("-V").output().is_err() {
        let strict = std::env::var("MIOS_TESTS_REQUIRE_TOOLS").is_ok_and(|v| v == "1");
        assert!(!strict, "tmux is missing");
        return;
    }
    let editor = Editor::new("");
    struct Server<'a>(&'a Editor);
    impl Server<'_> {
        fn tmux(&self, args: &[&str]) -> String {
            let mut command = self.0.command("tmux");
            let done = done(
                command
                    .args(["-L", "controls", "-f", "/dev/null"])
                    .args(args),
            );
            assert_eq!(done.code, 0, "{args:?}: {done:?}");
            done.out
        }
        fn shows(&self, wanted: &str) -> String {
            let end = Instant::now() + Duration::from_secs(60);
            loop {
                let screen = self.tmux(&["capture-pane", "-p", "-t", "c"]);
                if screen.contains(wanted) {
                    return screen;
                }
                assert!(Instant::now() < end, "{wanted:?} is not shown:\n{screen}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    impl Drop for Server<'_> {
        fn drop(&mut self) {
            let mut command = self.0.command("tmux");
            let _ = command.args(["-L", "controls", "kill-server"]).output();
        }
    }
    let server = Server(&editor);
    let run = format!(
        "'{}' --root '{}'; echo EXITED:$?; sleep 60",
        env!("CARGO_BIN_EXE_mios-controls"),
        editor.file("root").display()
    );
    server.tmux(&[
        "new-session",
        "-d",
        "-s",
        "c",
        "-x",
        "170",
        "-y",
        "45",
        &run,
    ]);
    let first = server.shows("valid:");
    for text in [
        "MiOS Controls",
        "1 Keyboard",
        "2 Mouse",
        "3 Controller",
        "4 Bindings",
        "5 Devices",
        "Esc",
        "Space",
        "? help",
    ] {
        assert!(first.contains(text), "{text}:\n{first}");
    }
    for (keys, shown) in [
        (&["]"][..], "context [desktop-2d]"),
        (&["3"], "Controller: "),
        (&["?"], "TAKING CONTROL"),
        (&["x"], "Controller: "),
        // Capture: the next key pressed is the one to look at.
        (&["1", "c"], "CAPTURE"),
        (&["x"], "key x ("),
        (&["/"], "search keys, buttons"),
        (&["-l", "launch-browser"], "Search \"launch-browser\": 1"),
        (
            &["Enter", "Enter"],
            "Guide + BTN_NORTH on the Controller drawing",
        ),
        (&["r"], "REBIND Guide + BTN_NORTH"),
        (
            &["Down", "Enter"],
            "Guide + BTN_NORTH <-> Guide + BTN_SOUTH (swapped)",
        ),
        (&[], "DRAFT (1 edit(s))"),
        (&["u"], "| saved |"),
        (&["U"], "DRAFT (1 edit(s))"),
        (&["u"], "| saved |"),
        (&["q"], "EXITED:0"),
    ] {
        if !keys.is_empty() {
            server.tmux(&[&["send-keys", "-t", "c"], keys].concat());
        }
        server.shows(shown);
    }
    assert!(!editor.user.exists(), "nothing was applied");
}
