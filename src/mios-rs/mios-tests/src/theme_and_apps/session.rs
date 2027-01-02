// AI-hint: Tests of the desktop session: its services, locking, on-screen keyboard, password dialogs, input methods and the theme and settings copies.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/fixtures/desktop-session/shell.js, usr/share/mios/mios.toml, tools/native/mios-gen/src/dotfiles_sync.rs
use super::needs;
use crate::support::*;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
};

const QML: &str = "usr/share/mios/quickshell";
const IBUS: &str = "usr/lib/systemd/user/mios-ibus.service";

fn value(path: &str) -> &'static toml::Value {
    setting(&path.split('/').collect::<Vec<_>>())
}
fn word(path: &str) -> &'static str {
    value(path).as_str().unwrap()
}
fn words(path: &str) -> Vec<&'static str> {
    match value(path).as_array() {
        Some(list) => list.iter().filter_map(|v| v.as_str()).collect(),
        None => word(path).split_whitespace().collect(),
    }
}
/// Every first group of the pattern.
fn all<'a>(pattern: &str, text: &'a str) -> BTreeSet<&'a str> {
    let found = Regex::new(pattern).unwrap();
    let groups = found.captures_iter(text);
    groups.map(|c| c.get(1).unwrap().as_str()).collect()
}
fn fixture(name: &str) -> &'static str {
    text(&format!("tests/fixtures/desktop-session/{name}"))
}
/// One check of the shell's own functions and bindings, run by node.
fn shell(check: &str) -> Check {
    needs(&["node"])?;
    let script = "tests/fixtures/desktop-session/shell.js";
    run("node").args([script, check]).ok().map(drop)
}
/// What a program says that reads its configuration and then stops, for want of a compositor.
fn without_compositor(program: &str) -> Result<String, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    let script = format!("ulimit -c 0; exec timeout 10 {program}");
    let done = run("bash")
        .args(["-c", &script])
        .env("XDG_RUNTIME_DIR", home.path())
        .env("XDG_CONFIG_DIRS", repo().join("etc/xdg"))
        .done()?;
    let said = done.out + &done.err;
    has(&said, &["Couldn't connect to a wayland compositor"])?;
    Ok(said)
}
/// Runs a shell file off screen with the password dialog in an ordinary window and a made-up polkit request.
fn quickshell(shell: &str, reply: &Path) -> Result<String, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    let (qs, runtime) = (home.path().join("qs"), home.path().join("4242")); // the user's number, as in /run/user/<uid>
    fs::create_dir(&runtime)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    run("cp")
        .args([Path::new("-r"), Path::new(QML), &qs])
        .ok()?;
    let window = Regex::new(r"(?m)^    (WlrLayershell\.|exclusionMode|anchors \{ top).*\n")?;
    let dialog = window.replace_all(text(&format!("{QML}/SecretPrompt.qml")), "");
    let input = "FloatingWindow {\n    property alias input: passwordInput";
    write(
        &qs.join("SecretPrompt.qml"),
        &dialog.replacen("PanelWindow {", input, 1),
    );
    let polkit = text(&format!("{QML}/PolkitPrompt.qml"));
    let loader = "property alias dialog: shown\n    QS.LazyLoader {\n        id: shown";
    let polkit = polkit
        .replace("PolkitAgent { id: agent }", fixture("polkit-agent.qml"))
        .replace("QS.LazyLoader {", loader);
    write(&qs.join("PolkitPrompt.qml"), &polkit);
    write(&qs.join("shell.qml"), shell);
    let done = run("timeout")
        .args(["15", "quickshell", "--no-color", "-p"])
        .args([qs.join("shell.qml")])
        .env("XDG_RUNTIME_DIR", runtime)
        .env("QT_QPA_PLATFORM", "offscreen")
        .env("QT_QUICK_BACKEND", "software")
        .env("USER", "me")
        .env("MIOS_SECRET_PROMPT_REPLY", reply)
        .done()?;
    Ok(done.out + &done.err)
}
/// A stand-in that logs its name and arguments and then exits with `code`.
fn logger(dir: &Path, name: &str, code: i32) {
    let log = dir.join("log");
    let script = format!(
        "#!/bin/sh\necho \"{name} $*\" >>'{}'\nexit {code}\n",
        log.display()
    );
    stand_in(dir, name, &script);
}
fn log(dir: &Path) -> String {
    fs::read_to_string(dir.join("log")).unwrap_or_default()
}

pub const CASES: &[Case] = &[
    ("GTK apps read the look mios.toml sets", || {
        has(text("etc/dconf/profile/user"), &["system-db:local"])?;
        let size = value("theme/font/size");
        let font = format!("{} {size}", word("theme/font/family"));
        let cursor = word("theme/cursor_linux/theme");
        let buttons = word("appearance/client_decoration_layout");
        for (key, value) in [
            ("interface/font-name", &*font),
            ("interface/monospace-font-name", &font),
            ("interface/gtk-theme", word("appearance/gtk_theme")),
            ("interface/icon-theme", word("appearance/icon_theme")),
            ("interface/cursor-theme", cursor),
            ("wm/preferences/button-layout", buttons),
        ] {
            let (group, name) = key.rsplit_once('/').unwrap();
            let group = format!("org/gnome/desktop/{group}");
            let shipped = unit_values(text("etc/dconf/db/local.d/00-mios-theme"), &group, name);
            assert_eq!(shipped, [format!("'{value}'")], "{key}");
        }
        // The image makes this theme the default one, and the compositor does not replace the setting.
        let default = format!("BIBATA_DIR=\"/usr/share/icons/{cursor}\"\n");
        has(text("automation/57-gnome.sh"), &[&default])?;
        let replaces = value("desktop/hyprland/config/cursor/sync_gsettings_theme");
        assert_eq!(replaces.as_bool(), Some(false));
        // With GTK_THEME set, libadwaita leaves out its own style: no MiOS colours, small headings, old buttons.
        let sets = Regex::new(r#"(?m)^[ \t]*[^#\s].*\bGTK_THEME=[\w"$]|^[ \t]*GTK_THEME=[\w"$]"#)?;
        assert!(sets.is_match("export GTK_THEME=x") && !sets.is_match("# GTK_THEME=x"));
        for file in files(
            r"^(usr/lib/environment\.d/.*\.conf|.*flatpak/overrides/global|.*/(10-locale-theme.sh|mios-flatpak-init|mios-gui-launch))$",
        ) {
            assert!(!sets.is_match(text(file)), "{file} sets GTK_THEME");
        }
        Ok(())
    }),
    ("Qt apps know the style the session names", || {
        needs(&["qt6ct"])?;
        let home = tempfile::tempdir()?;
        // Any widget program does: this one stays until it is stopped.
        let mut app = run("timeout")
            .args(["3", "qt6ct"])
            .env("XDG_RUNTIME_DIR", home.path());
        for file in files(r"^usr/lib/environment\.d/.*\.conf$") {
            for line in text(file).lines().filter(|line| line.starts_with("QT_")) {
                let (name, value) = line.split_once('=').unwrap();
                app = app.env(name, value);
            }
        }
        let app = app
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("QT_FORCE_STDERR_LOGGING", "1")
            .done()?;
        assert_eq!(app.code, 124, "{}", app.err);
        lacks(&app.err, &["invalid style override"])
    }),
    ("a Steam pop-up becomes a MiOS notification", || {
        let dir = tempfile::tempdir()?;
        let script =
            "#!/bin/sh\n{ printf '%s|' \"${0##*/}\" \"$@\"; echo; } >>\"${0%/*}/log\"\necho '[]'\n";
        for name in ["hyprctl", "notify-send"] {
            stand_in(dir.path(), name, script);
        }
        for (address, refused) in [("55a8e1b20", false), (r#"1"})os.exit()"#, true)] {
            let event = format!("openwindow>>{address},1,steam,notificationtoasts_48_desktop");
            let bridge = miosd("mios-steam-notify-bridge").args(["--test-event", &event]);
            let done = bridge.path_first(dir.path()).done()?;
            let said = (done.code, done.err.contains("not a window address"));
            assert_eq!(said, (0, refused), "{}", done.err);
        }
        let log = log(dir.path());
        let mut closed = log.lines().filter(|l| l.starts_with("hyprctl|dispatch|"));
        let close = r#"hyprctl|dispatch|hl.dsp.window.close({window = "address:0x55a8e1b20"})|"#;
        assert_eq!((closed.next(), closed.next()), (Some(close), None));
        has(&log, &["notify-send|-a|Steam|"])
    }),
    ("the desktop target starts every unit of its own", || {
        let wanted = words("user_units/mios-desktop.target/Unit/Wants");
        let mut members = 0;
        for (name, unit) in value("user_units").as_table().unwrap() {
            let by = unit.get("Install").and_then(|i| i.get("WantedBy"));
            if by.is_some_and(|by| by.to_string().contains("mios-desktop.target")) {
                members += 1;
                assert!(
                    wanted.contains(&&**name),
                    "mios-desktop.target does not want {name}"
                );
            }
        }
        assert!(members > 5 && wanted.contains(&"mios-shell.service"));
        // Exit codes 1 to 254 skip the shell quietly; anything else starts it or counts as a failure to retry.
        let ready = word("user_units/mios-shell.service/Service/ExecCondition");
        lacks(ready, &["hyprctl"])?; // it could wait for a compositor that hangs
        for display in ["wayland-missing", ""] {
            let runtime = tempfile::tempdir()?;
            let ready = run("sh")
                .args([ready.trim_start_matches('/')])
                .env("XDG_RUNTIME_DIR", runtime.path());
            let done = ready.env("WAYLAND_DISPLAY", display).done()?;
            assert!((1..126).contains(&done.code), "{}: {}", done.code, done.err);
        }
        Ok(())
    }),
    ("IBus runs for Hyprland, never beside GNOME's", || {
        let unit = text(IBUS);
        for wanted in [
            "Type=exec",
            "ExecStart=/usr/bin/ibus-daemon --panel disable --xim",
            "ConditionEnvironment=XDG_CURRENT_DESKTOP=Hyprland",
            "Requisite=graphical-session.target",
        ] {
            assert!(unit.lines().any(|line| line == wanted), "{wanted}");
        }
        let never = "BusName= --replace --enable-wayland-im XMODIFIERS \nWants= \nRequires=";
        lacks(unit, &never.split(' ').collect::<Vec<_>>())?;
        let second = |key| unit_values(unit, "Service", key)[1];
        has(second("ExecCondition"), &["NameHasOwner"])?;
        has(second("ExecStartPost"), &["GetConnectionUnixProcessID"])?;
        let units = toml::to_string(value("user_units"))?;
        lacks(
            &units,
            &["BusName = \"org.freedesktop.IBus\"", "/10-mios-xim.conf"],
        )?;
        // The unit's own condition, with a stand-in for systemctl.
        let dir = tempfile::tempdir()?;
        let answer = "#!/bin/sh\n[ \"$6\" = gnome-session-initialized.target ] && echo \"$STATE\"\nexit $FAILS\n";
        let systemctl = stand_in(dir.path(), "systemctl", answer);
        let guard = unit_values(unit, "Service", "ExecCondition")[0].replace("$$", "$");
        let guard = guard.replace("/usr/bin/systemctl", systemctl.to_str().unwrap());
        for case in "inactive 0 starts,failed 0 starts,active 0,activating 0,deactivating 0,unknown 0, 0,inactive 1".split(',') {
            let state: Vec<_> = case.split(' ').collect();
            let guard = run("sh")
                .args(["-c", &guard])
                .env("STATE", state[0])
                .env("FAILS", state[1]);
            let (done, starts) = (guard.done()?, state.len() == 3);
            assert_eq!(done.code == 0, starts, "GNOME session {case}: {}", done.err);
        }
        Ok(())
    }),
    ("systemd accepts the IBus unit beside Fedora's", || {
        needs(&["systemd-analyze"])?;
        let dir = tempfile::tempdir()?;
        let put = |name: &str, text: &str| write(&dir.path().join(name), text);
        let bus = "[Service]\nType=dbus\nBusName=org.freedesktop.IBus\nExecStart=/usr/bin/true\n";
        put("org.freedesktop.IBus.session.GNOME.service", bus); // Fedora's units hold the bus name
        put("second.service", bus);
        put("dbus.service", "[Service]\nExecStart=/usr/bin/true\n");
        let bare = "[Unit]\nDefaultDependencies=no\n";
        put(
            "dbus.socket",
            &format!("{bare}[Socket]\nListenStream=%t/bus\n"),
        );
        for name in "basic.target shutdown.target graphical-session.target mios-desktop.target session.slice app.slice".split(' ') {
            put(name, bare);
        }
        let programs = Regex::new("/usr/bin/(ibus-daemon|gdbus|bash)")?;
        put(
            "mios-ibus.service",
            &programs.replace_all(text(IBUS), "/usr/bin/true"),
        );
        let verify = |unit: &str| {
            let units = ["org.freedesktop.IBus.session.GNOME.service", unit]
                .map(|unit| dir.path().join(unit));
            run("systemd-analyze")
                .args(["--user", "verify", "--man=no", "--generators=no"])
                .args(units)
                .env("XDG_RUNTIME_DIR", dir.path())
                .env("SYSTEMD_UNIT_PATH", dir.path())
        };
        verify("mios-ibus.service").ok()?;
        verify("second.service")
            .refused("same bus name org.freedesktop.IBus")
            .map(drop)
    }),
    ("the IBus portal finds the daemon the unit starts", || {
        needs(&[
            "dbus-run-session",
            "gdbus",
            "ibus-daemon",
            "/usr/libexec/ibus-portal",
        ])?;
        let unit = text(IBUS).replace("$$", "$");
        let line = |key, n: usize| unit_values(&unit, "Service", key)[n];
        // The daemon's children may outlive the session and hold its output, so that goes to a file.
        let script = "export XDG_RUNTIME_DIR=$HOME XDG_CONFIG_HOME=$HOME/config XDG_CACHE_HOME=$HOME/cache XDG_DATA_HOME=$HOME/data
            timeout --kill-after=2 50 dbus-run-session -- bash tests/fixtures/desktop-session/ibus-session.sh >\"$HOME/log\" 2>&1 || code=$?
            cat \"$HOME/log\"; exit ${code:-0}";
        run("bash")
            .args(["-c", script])
            .env("PRECHECK", line("ExecCondition", 1))
            .env("DAEMON", line("ExecStart", 0))
            .env("READY", line("ExecStartPost", 0))
            .env("OWNER", line("ExecStartPost", 1))
            .env("XDG_SESSION_TYPE", "wayland")
            .env("GSETTINGS_BACKEND", "memory")
            .env("NO_AT_BRIDGE", "1")
            .ok()
            .map(drop)
    }),
    ("the keyboard types where it was opened", || shell("keys")),
    ("several fingers type at once", || shell("fingers")),
    ("no layout repeats a key or loses a character", || {
        shell("layouts")
    }),
    ("a controller stays inside the keyboard", || {
        shell("controller")
    }),
    ("the dock makes room for its keyboard", || shell("dock")),
    ("the drawer and the search show an app once", || {
        shell("apps")
    }),
    ("a phone's portal shows its own touch menus", || {
        assert!(value("desktop/mobile/breakpoint_px").is_integer());
        has(
            text("usr/bin/mios-portal"),
            &["mobile_breakpoint=$(mios-toml-get desktop.mobile breakpoint_px)"],
        )?;
        shell("menus")
    }),
    ("a lock request reaches a locker that starts", || {
        let packages = words("packages/hyprland/pkgs");
        // Hyprland warns on screen at every start without hyprland-dialog (hyprland-guiutils).
        for package in ["hyprlock", "hypridle", "hyprland-guiutils"] {
            assert!(packages.contains(&package), "{package} is not installed");
        }
        assert!(words("user_units/mios-desktop.target/Unit/Wants").contains(&"hypridle.service"));
        let lock = word("desktop/topbar/commands/lock");
        assert_eq!(lock, "hyprlock");
        let idle = text("etc/xdg/hypr/hypridle.conf").lines();
        let idle: BTreeMap<_, _> = idle
            .filter_map(|line| line.trim().split_once(" = "))
            .collect();
        assert!(idle["lock_cmd"].ends_with(&format!("|| {lock}")));
        // Asked from outside the session on the screen: without "auto" logind finds no session to lock.
        let asks = [idle["before_sleep_cmd"], word("recipes/lock-screen/linux")];
        assert_eq!(asks, ["loginctl lock-session auto"; 2]);
        needs(&["hyprlock", "hypridle"])?;
        lacks(&without_compositor("hyprlock")?, &["Config"])?;
        // "No rules configured" is right: it locks on request, not after a while.
        let said = without_compositor("hypridle")?;
        let said = said.replace("Config has errors:\nNo rules configured\n", "");
        lacks(&said, &["Config has errors"])
    }),
    ("the drawer's tiles have an icon and open a page", || {
        let mut icons = BTreeSet::new();
        for (name, tile) in value("desktop/launchers").as_table().unwrap() {
            let has = |key| tile.get(key).and_then(|v| v.as_str()).unwrap_or_default();
            assert!(!has("path").starts_with("/v1"), "{name} opens an API");
            icons.insert(has("icon"));
        }
        // Not from the theme: files, Flatpak app IDs, and cockpit, which its own package brings.
        icons.retain(|icon| !icon.is_empty() && !icon.contains(['/', '.']) && *icon != "cockpit");
        assert!(!icons.is_empty());
        let share = Path::new("/usr/share/icons");
        if !share.join("AdwaitaLegacy").is_dir() {
            return skip("the icon theme is not installed");
        }
        let themes = [word("appearance/icon_theme"), "AdwaitaLegacy", "hicolor"]
            .map(|theme| share.join(theme));
        let find = run("find")
            .args(themes)
            .args(["-name", "*.*", "-printf", "%f\n"]);
        let have = find.done()?.out;
        let have = all(r"(?m)^(.*)\.[^.]*$", &have);
        let missing: Vec<_> = icons.difference(&have).collect();
        assert!(missing.is_empty(), "{missing:?}");
        Ok(())
    }),
    ("an administrator is asked for their own password", || {
        let loader = Regex::new(r"QS\.LazyLoader \{ (.*PolkitPrompt\.qml.*) \}")?;
        let config = text(&format!("{QML}/Config.qml"));
        let loader = &loader
            .captures(config)
            .ok_or("the shell loads no polkit agent")?[1];
        needs(&["quickshell"])?;
        let shell = fixture("polkit-shell.qml").replace("LOADER", loader);
        let said = quickshell(&shell, Path::new(""))?;
        let shown = said.lines().filter_map(|l| Some(&l[l.find("SHOWN")?..]));
        let shown: Vec<_> = shown.collect();
        let asked = |problem| format!("SHOWN [Install software  Password of renamed:] [{problem}]");
        let problems = ["", "That password was not accepted. Try again.", ""];
        assert_eq!(shown, problems.map(asked), "{said}");
        has(&said, &["ANSWER renamed pw", "CANCELLED"])
    }),
    ("the password dialog answers in its private file", || {
        // A panel gets no keyboard input unless it asks for it.
        let asks = "\n    WlrLayershell.keyboardFocus: WlrKeyboardFocus.Exclusive\n";
        has(text(&format!("{QML}/SecretPrompt.qml")), &[asks])?;
        needs(&["quickshell"])?;
        let reply = tempfile::NamedTempFile::new()?;
        let said = quickshell(fixture("secret-shell.qml"), reply.path())?;
        assert_eq!(fs::read_to_string(reply.path())?, "pw", "{said}");
        Ok(())
    }),
    ("the shell loads every component", || {
        let comment = Regex::new("//[^\n]*")?;
        let mut parts = BTreeMap::new();
        for file in files("^usr/share/mios/quickshell/[^/]*\\.qml$") {
            let name = Path::new(file).file_stem().unwrap().to_str().unwrap();
            parts.insert(name, comment.replace_all(text(file), ""));
        }
        // Config, Nested, SecretPrompt and PlayMode start on their own; no panel uses the portal client yet.
        let mut queue = vec!["Config", "Nested", "SecretPrompt", "PlayMode", "PortalData"];
        let mut seen = BTreeSet::new();
        while let Some(name) = queue.pop() {
            if seen.insert(name) {
                let named = all(r"\b([A-Z]\w*)\b", &parts[name]);
                let known = parts.keys().filter(|part| named.contains(*part));
                queue.extend(known);
            }
        }
        let unused: Vec<_> = parts.keys().filter(|name| !seen.contains(*name)).collect();
        assert!(unused.is_empty(), "nothing loads {unused:?}");
        // The settings menu, mios.toml and `miosd topbar` know the same items.
        let config = text(&format!("{QML}/Config.qml"));
        let menu = all(r#"\{key: "(\w+)", label:"#, config);
        let list = Regex::new(r"(?s)pub const ITEMS: &\[&str\] = &\[(.*?)\];")?;
        let list = list
            .captures(text("src/mios-rs/miosd/src/main.rs"))
            .unwrap();
        let accepted = all(r#""(\w+)""#, list.get(1).unwrap().as_str());
        assert!(menu.is_subset(&accepted), "{menu:?} / {accepted:?}");
        let declared = value("desktop/topbar/visibility").as_table().unwrap();
        assert_eq!(menu, declared.keys().map(|key| &**key).collect());
        assert!(parts
            .values()
            .any(|part| part.contains(r#"shown("notifications")"#)));
        Ok(())
    }),
    ("the theme bridge falls back to its script", || {
        let unit = text("usr/lib/systemd/system/mios-sync-theme.service");
        for wanted in [
            "Type=oneshot",
            "SuccessExitStatus=0 1",
            "After=local-fs.target",
            "Before=mios-agent-pipe.service hermes-dashboard.service",
        ] {
            assert!(unit.lines().any(|line| line == wanted), "{wanted}");
        }
        let start = unit_values(unit, "Service", "ExecStart")[0];
        let body = Regex::new(r"(?ms)^        dotfiles\)\n\s*shift\n(.*?)^            ;;")?;
        let shell = text("etc/profile.d/50-mios.sh");
        let verb = &body.captures(shell).ok_or("no dotfiles verb")?[1];
        let verb = format!("f() {{\n{verb}\n}}\nf status");
        // (command, the stand-ins there are and their exit codes) -> (exit code, those that ran)
        for (command, there, code, ran) in [
            (start, "miosd 0 script 0", 0, "miosd"),
            (start, "miosd 2 script 0", 0, "miosd script"),
            (start, "script 0", 0, "script"),
            (&verb, "miosd 1 script 0 mounted 0", 1, "miosd"),
            (&verb, "miosd 2 script 0 mounted 0", 0, "miosd script"),
            (&verb, "script 0 mounted 0", 0, "script"),
            (&verb, "mounted 0", 0, "mounted"),
        ] {
            let dir = tempfile::tempdir()?;
            for pair in there.split(' ').collect::<Vec<_>>().chunks(2) {
                logger(dir.path(), pair[0], pair[1].parse()?);
            }
            let at = |name| dir.path().join(name).display().to_string();
            let line = command
                .replace("/mnt/m/usr/libexec/mios/mios-dotfiles", &at("mounted"))
                .replace("/usr/libexec/mios/mios-dotfiles", &at("script"))
                .replace("/usr/libexec/mios/mios-sync-theme", &at("script"));
            // By full path: PATH holds nothing but the stand-ins.
            let bash = run("/bin/bash").args(["-c", &line]);
            let done = bash.env("PATH", dir.path()).done()?;
            let (to_miosd, to_script) = match command == start {
                true => ("dotfiles sync --bridge-only", "--bridge-only"),
                false => ("dotfiles status", "status"),
            };
            let line = |name| match name {
                "miosd" => format!("miosd {to_miosd}\n"),
                _ => format!("{name} {to_script}\n"),
            };
            let ran: String = ran.split(' ').map(line).collect();
            let seen = (done.code, log(dir.path()));
            assert_eq!(seen, (code, ran), "{there}: {}", done.err);
        }
        // The real miosd knows the unit's command and passes the renderer's exit code on.
        let dir = tempfile::tempdir()?;
        let real = native("miosd").args(["dotfiles", "sync", "--bridge-only"]);
        let real = real.env("MIOS_TOML_ROOT", dir.path()).done()?;
        assert_eq!(real.code, 3, "{}", real.err);
        has(&real.err, &["mios-dotfiles-render"])
    }),
    (
        "the theme script asks miosd first and does the work itself only without one",
        || {
            let off = "[migration]\nuse_native_sync_theme = false\n";
            let bridge: &[&str] = &["--bridge-only"];
            // (miosd's exit code, the switch, the user's settings, arguments) -> (exit code, what miosd got,
            // whether the script wrote the theme)
            for (miosd, switch, user, args, code, asked, wrote) in [
                (Some(0), "", "", &[][..], 0, Some(""), false),
                (
                    Some(0),
                    "",
                    "",
                    &["--check", "--apply-home", "--bogus"],
                    0,
                    Some(" --check --apply-home"),
                    false,
                ),
                (Some(1), "", "", bridge, 1, Some(" --bridge-only"), false),
                (Some(2), "", "", bridge, 0, Some(" --bridge-only"), true),
                (Some(126), "", "", bridge, 0, Some(" --bridge-only"), true),
                (Some(127), "", "", bridge, 0, Some(" --bridge-only"), true),
                (None, "", "", bridge, 0, None, true),
                (Some(0), "false", "", bridge, 0, None, true),
                (Some(0), "", off, bridge, 0, None, true),
                (
                    Some(0),
                    "true",
                    off,
                    bridge,
                    0,
                    Some(" --bridge-only"),
                    false,
                ),
            ] {
                let dir = tempfile::tempdir()?;
                let at = |name: &str| dir.path().join(name);
                // PATH holds the few commands the script needs, and miosd only where there is one.
                for name in ["sed", "head", "dirname", "chmod", "mkdir"] {
                    let found = run("sh").args(["-c", &format!("command -v {name}")]).ok()?;
                    symlink(found.trim(), at(name))?;
                }
                if let Some(code) = miosd {
                    logger(dir.path(), "miosd", code);
                }
                let script = "#!/bin/sh\nmkdir -p \"$MIOS_THEME_OUT_DIR\"\ncd \"$MIOS_THEME_OUT_DIR\"\n: >theme.json\n: >mios-theme.css\n";
                let engine = stand_in(dir.path(), "engine", script);
                write(&at("user.toml"), user);
                let done = run("/bin/bash")
                    .args(["usr/libexec/mios/mios-sync-theme"])
                    .args(args)
                    .env("PATH", dir.path())
                    .env("MIOS_DOTFILES_RENDER", &engine)
                    .env("MIOS_THEME_OUT_DIR", at("out"))
                    .env("MIOS_NATIVE_SYNC_THEME", switch)
                    .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
                    .env("MIOS_HOST_TOML", at("none"))
                    .env("MIOS_USER_TOML", at("user.toml"))
                    .done()?;
                let label = format!("miosd {miosd:?}, switch {switch:?}, {args:?}: {}", done.err);
                let asked = asked.map_or(String::new(), |rest| {
                    format!("miosd dotfiles sync --global{rest}\n")
                });
                assert_eq!((done.code, log(dir.path())), (code, asked), "{label}");
                assert_eq!(at("out/theme.json").exists(), wrote, "{label}");
                let said = done.err.contains("miosd unavailable");
                assert_eq!(
                    said,
                    wrote && miosd.is_some() && !log(dir.path()).is_empty(),
                    "{label}"
                );
            }
            Ok(())
        },
    ),
    ("a tree is checked against its own settings alone", || {
        let theme = "etc/btop/themes/mios.theme";
        let template = "usr/share/mios/theme/templates/btop-mios.theme.tmpl";
        let dir = tree(&["usr/share/mios/mios.toml", template, theme]);
        let user = dir.path().join("user.toml");
        write(&user, "[colors]\nbg = \"#010203\"\nfg = \"#040506\"\n");
        let check = |names: &[&str]| {
            let run = native("miosd")
                .args(["dotfiles", "--root"])
                .args([dir.path()]);
            run.args(["check"])
                .args(names)
                .env("MIOS_USER_TOML", &user)
                .done()
        };
        let done = check(&["btop"])?;
        assert_eq!(done.code, 0, "{}", done.err);
        has(&done.out, &["match the SSOT projection"])?;
        assert_eq!(check(&["nope-*"])?.code, 2);
        let old = fs::read_to_string(dir.path().join(theme))?;
        write(&dir.path().join(theme), &old.replacen('#', "x", 1));
        let done = check(&["btop"])?;
        assert_eq!(done.code, 1, "{}", done.err);
        has(
            &done.err,
            &["btop: etc/btop/themes/mios.theme drifted from SSOT projection"],
        )
    }),
    ("a Windows theme switch reaches the WSL desktop", || {
        let key = |name: &str| value(&format!("theme/wsl_bridge/{name}"));
        assert!(key("poll_interval_s").is_integer());
        let name = |name| key(name).as_str().unwrap();
        let dark = [name("dark_color_scheme"), name("dark_gtk_theme")];
        let light = [name("light_color_scheme"), name("light_gtk_theme")];
        let flip = "@DIR@/reproject flip";
        let shipped = text("usr/share/mios/mios.toml").replace(name("reproject_cmd"), flip);
        let own = |command: &str| {
            format!(
                r#"[theme.wsl_bridge]
light_color_scheme="lt"
light_gtk_theme="my-light"
dark_color_scheme="dk"
dark_gtk_theme="my-dark"
reproject_cmd="{command}"
"#
            )
        };
        let (own, silent, broken) = (own(flip), own(""), own("/nonexistent/x"));
        let my_light = Some(["lt", "my-light"]);
        // (settings, registry value, WSLg's folder) -> (what is set, whether the theme is projected again)
        for (toml, light_now, wslg, set, again) in [
            (&*shipped, 1, ".", Some(light), true),
            (&*shipped, 0, ".", Some(dark), true),
            ("[theme]\nmode='dark'\n", 0, ".", Some(dark), false),
            (&*own, 1, ".", my_light, true),
            (&*silent, 0, ".", Some(["dk", "my-dark"]), false),
            (&*broken, 1, ".", my_light, false),
            (&*own, 1, "none", None, false),
            (&*own, 7, ".", None, false),
        ] {
            let temporary = tempfile::tempdir()?;
            let dir = temporary.path();
            logger(dir, "gsettings", 0);
            logger(dir, "reproject", 0);
            let answer = "#!/bin/sh\nprintf '    AppsUseLightTheme    REG_DWORD    0x";
            stand_in(dir, "reg.exe", &format!("{answer}{light_now}\\r\\n'\n"));
            let toml = toml.replace("@DIR@", dir.to_str().unwrap());
            write(&dir.join("vendor.toml"), &toml);
            let mut bridge = run("bash")
                .args(["usr/libexec/mios/wsl-theme-bridge.sh"])
                .path_first(dir)
                .env("MIOS_THEME_ONCE", "1")
                .env("MIOS_THEME_WSLG_DIR", dir.join(wslg))
                .env("MIOS_VENDOR_TOML", dir.join("vendor.toml"))
                .env("MIOS_HOST_TOML", dir.join("none"))
                .env("MIOS_USER_TOML", dir.join("none"));
            if toml.starts_with("[theme]") {
                bridge = bridge.env("MIOS_THEME_WSL_BRIDGE_REPROJECT_CMD", "");
            }
            let mut expected = String::new();
            if let Some([scheme, theme]) = set {
                let group = "gsettings set org.gnome.desktop.interface";
                expected = format!("{group} color-scheme {scheme}\n{group} gtk-theme {theme}\n");
            }
            expected += if again { "reproject flip\n" } else { "" };
            bridge.ok()?;
            assert_eq!(log(dir), expected, "{light_now} {wslg}");
        }
        Ok(())
    }),
    ("sync-dotfiles repairs every stale editor copy", || {
        const VSCODE: &str = ".dotfiles/vscode/settings.json";
        const SERVER: &str = ".dotfiles/code-server/settings.json";
        const KEYS: &str = "usr/share/mios/keybindings/vscode-settings.json";
        const THEME: &str = "usr/share/mios/extensions/mios-theme-mobile";
        const BOOT: &str = "boot/.devcontainer/devcontainer.json";
        const STALE: &str = "etc/skel/.vscode/extensions/mios-theme-mobile/stale.txt";
        const DEV: &str = ".devcontainer/devcontainer.json";
        const SKEL: &str = "etc/skel/.vscode/settings.json";
        const CSS: &str = ".dotfiles/code-server/code-server-terminal.css";
        const LINK: &str = "home/.vscode-server/extensions/mios-theme-mobile";
        let mut containers = words("dotfiles/vscode/client_portable_surfaces");
        let workspace = containers.pop().unwrap();
        assert!(workspace.ends_with(".code-workspace") && containers.contains(&DEV));
        let bootstrap = words("dotfiles/vscode/bootstrap_client_portable_surfaces");
        assert_eq!(bootstrap, [DEV]);
        let mut inputs = files(&format!("^{THEME}/"));
        inputs.extend([VSCODE, SERVER, KEYS]);
        inputs.extend(&containers);
        // These run an image as it is; the others build on the same one.
        let ready = words("dotfiles/devcontainer/image_surfaces");
        inputs.extend(&ready);
        let image = word(&word("dotfiles/devcontainer/image_key").replace('.', "/"));
        let mios = tree(&inputs);
        let at = |file: &str| mios.path().join(file);
        let read = |file: &str| fs::read_to_string(at(file)).unwrap();
        let json = |file: &str| serde_json::from_str::<Value>(&read(file)).unwrap();
        // The tables the projection reads: the whole file takes a debug build seconds to parse.
        let used = [
            "dotfiles",
            "theme",
            "ports",
            "ai",
            "workspace",
            "identity",
            "image",
        ];
        let mut toml = settings().clone();
        toml.retain(|table, _| used.contains(&table));
        write(&at("usr/share/mios/mios.toml"), &toml::to_string(&toml)?);
        let sync = |args: &[&str]| {
            let sync = native("mios-gen").args(["sync-dotfiles"]).args(args);
            let sync = sync.env("MIOS_ROOT", mios.path()).env("HOME", at("home"));
            sync.env("MIOS_BOOTSTRAP_ROOT", at("boot"))
        };
        let wanted = [VSCODE, SERVER].map(json);

        // Sets a key of a JSON file; null deletes it.
        let edit = |file: &str, key: &str, new: Value| {
            let mut data = json(file);
            match new {
                Value::Null => drop(data.as_object_mut().unwrap().remove(key)),
                new => data[key] = new,
            }
            write(&at(file), &serde_json::to_string_pretty(&data).unwrap());
        };
        edit(SERVER, "window.density.layout", "comfortable".into());
        edit(VSCODE, "workbench.experimental.modernUI", Value::Null);
        for key in json(KEYS).as_object().unwrap().keys() {
            edit(VSCODE, key, Value::Null);
        }
        for file in &containers {
            edit(file, "remoteUser", "mios-dev".into());
        }
        for file in &ready {
            edit(file, "image", "registry.example/other".into());
        }
        let mut build = json(DEV)["build"].clone();
        build["args"]["MIOS_IMAGE_REF"] = "registry.example/other".into();
        edit(DEV, "build", build);
        for (file, stale) in [
            (SKEL, "{}\n"),
            (CSS, "/* stale copy */\n"),
            (STALE, "old\n"),
            (BOOT, &*read(DEV)),
            ("home/.config/Code/User/other", ""),
            ("home/.local/share/code-server/User/other", ""),
            ("home/.vscode-server/extensions/other", ""),
        ] {
            write(&at(file), stale);
        }
        fs::set_permissions(at(DEV), fs::Permissions::from_mode(0o755))?;
        fs::set_permissions(at(SKEL), fs::Permissions::from_mode(0o600))?;
        symlink("/nonexistent-theme", at(LINK))?;

        let named = sync(&["--check"]).refused("remoteUser 'mios-dev' must not be set")?;
        let stale = [
            "vscode/settings.json: workbench.experimental.modernUI is '<absent>'",
            "code-server/settings.json: window.density.layout is 'comfortable'",
            "terminal shortcut settings differ from [keybindings] projection",
            ".dotfiles/code-server/code-server-terminal.css: stale copy",
            "etc/skel/.vscode/settings.json: byte copy differs",
            ".vscode/settings.json: byte copy is missing",
            workspace,
            "build.args.MIOS_IMAGE_REF 'registry.example/other' differs from",
            "image 'registry.example/other' differs from",
        ];
        has(&named, &stale)?;
        assert!(!at(workspace).exists(), "--check wrote a file");
        has(&sync(&[]).ok()?, &["5 targets + the client-portable"])?;

        assert_eq!([VSCODE, SERVER].map(json), wanted);
        for (source, copies) in [
            (
                VSCODE,
                "etc/skel/.vscode etc/skel/.config/Code/User .vscode home/.config/Code/User",
            ),
            (
                SERVER,
                "etc/skel/.local/share/code-server/User home/.local/share/code-server/User",
            ),
        ] {
            for folder in copies.split(' ') {
                assert_eq!(
                    read(&format!("{folder}/settings.json")),
                    read(source),
                    "{folder}"
                );
            }
        }
        let mobile = "usr/share/mios/agents/code-server-mobile-settings.json";
        assert_eq!(read(mobile), read(SERVER));
        let mode = |file| fs::metadata(at(file)).unwrap().permissions().mode() & 0o777;
        assert_eq!([mode(SKEL), mode(DEV)], [0o600, 0o755]);
        containers.push(BOOT);
        for file in &containers {
            assert!(json(file).get("remoteUser").is_none(), "{file}");
        }
        for file in [DEV, BOOT] {
            assert_eq!(
                json(file)["build"]["args"]["MIOS_IMAGE_REF"],
                image,
                "{file}"
            );
        }
        for file in &ready {
            assert_eq!(json(file)["image"], image, "{file}");
        }
        let workspace = json(workspace);
        assert!(workspace["folders"].is_array() && workspace["settings"].is_object());
        assert!(!at(CSS).exists() && !at("home/.vscode-server/data").exists());
        for skel in ["etc/skel/.vscode", "etc/skel/.local/share/code-server"] {
            let copy = at(&format!("{skel}/extensions/mios-theme-mobile"));
            run("diff")
                .args([Path::new("-r"), &at(THEME), &copy])
                .ok()?;
        }
        let link = fs::read_link(at(LINK))?;
        assert_eq!(link, Path::new("/nonexistent-theme"), "the user's own link");
        has(&sync(&["--check"]).ok()?, &["projections in sync."])?;

        // --client-surfaces looks at, and writes, only what browsers and containers read.
        fs::remove_file(at(".vscode/settings.json"))?;
        sync(&["--check"]).refused("DRIFT .vscode/settings.json: byte copy is missing")?;
        sync(&["--check", "--client-surfaces"]).ok()?;
        sync(&["--client-surfaces"]).ok()?;
        assert!(!at(".vscode/settings.json").exists());
        edit(
            ready[0],
            "build",
            serde_json::json!({"dockerfile": "Containerfile"}),
        );
        sync(&["--check"]).refused("an image surface runs the image unchanged")?;
        edit(ready[0], "build", Value::Null);
        edit(DEV, "build", Value::Null);
        sync(&["--check"])
            .refused("needs a build object with an args object")
            .map(drop)
    }),
];
