// AI-hint: Tests of Flatpak apps and the default browser: the image build installs the chosen apps, apps start with a small environment and safe streams, web links open MiOS-Portal, and test buses stay off the user's document portal.
// AI-related: src/mios-rs/mios-tests/src/support.rs, automation/61-flatpak-bake.sh, usr/libexec/mios/mios-flatpak-run, usr/libexec/mios/mios-desktop-launch, etc/xdg/mimeapps.list
use super::*;
use std::os::unix::fs::PermissionsExt;
use toml::{Table, Value};

impl Tree {
    /// A script run in this checkout, which it knows as $REPO, with this folder as $DIR.
    fn bash(&self, script: &str) -> Run {
        let script = format!("export REPO=\"$PWD\" PATH=\"$DIR/bin:$PATH\"\n{script}");
        run("bash").args(["-c", &script]).env("DIR", self.0.path())
    }
    /// A stand-in program that $DIR/bin puts before the real one.
    fn program(&self, name: &str, script: &str) {
        stand_in(&self.at("bin"), name, script);
    }
}

const FLATPAK: &str = r#"#!/bin/bash
echo "$*" >> "$DIR/log"
case "$1" in
    remote-list)
        {
            printf 'flathub\thttps://example.invalid\n'
            [[ -n ${FRESH:-} && ! -e added ]] || printf 'fedora\toci+https://example.invalid\n'
        } | if [[ "$*" == *name,url* ]]; then cat; else cut -f1; fi ;;
    remote-modify) [[ -z ${NO_ENABLE:-} || "$*" != *fedora ]] ;;
    remote-add)
        [[ -n ${FRESH:-} && "$*" == *"fedora oci+https://registry.fedoraproject.org" ]] || exit 7
        touch added ;;
    remote-info)
        [[ -e added && -z ${NO_METADATA:-} && "$*" == *"--show-runtime fedora org.gnome."* ]] || exit 1
        echo "org.fedoraproject.Platform/x86_64/$FRESH" ;;
    install)
        dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus \
            org.freedesktop.DBus.ListNames >/dev/null || exit 1
        if [[ "$*" == *"fedora "* ]] && ! gdbus call --session --dest org.freedesktop.DBus \
            --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner \
            org.flatpak.Authenticator.Oci | grep -q true; then
            echo 'no OCI authenticator on the bus'; exit 1
        fi
        if [[ "$*" == *${BROKEN:-nothing} ]]; then echo 'bsdtar: planted diagnostic'; exit 1; fi ;;
    *) exit 1 ;;
esac
"#;
/// Owns the authenticator's real bus name until it is stopped.
const AUTHENTICATOR: &str = r#"#!/usr/bin/env python3
import ctypes, os
open(os.environ["DIR"] + "/pid", "w").write(str(os.getpid()))
gio, glib = ctypes.CDLL("libgio-2.0.so.0"), ctypes.CDLL("libglib-2.0.so.0")
glib.g_main_loop_new.restype = ctypes.c_void_p
if "NO_NAME" not in os.environ:
    gio.g_bus_own_name(2, b"org.flatpak.Authenticator.Oci", 0, *[ctypes.c_void_p()] * 5)
glib.g_main_loop_run(ctypes.c_void_p(glib.g_main_loop_new(None, 0)))
"#;
const BAKE: &str = r#"cd "$DIR"
mkdir -p automation/lib "a share/vendored"
touch "a share/vendored/org.example.Local.flatpak"
for as in log:'' ok:'OK ' warn:'WARN ' err:'ERROR ' skip:'SKIP '; do
    echo "mios_${as%%:*}() { echo \"${as#*:}\$*\"; }"
done > automation/lib/common.sh
echo 'export MIOS_DESKTOP_FLATPAKS=org.example.ResolverDefault' >> automation/lib/common.sh
bake=automation/61-flatpak-bake.sh
sed "s|/usr/libexec/flatpak-oci-authenticator|$DIR/bin/authenticator|" "$REPO/$bake" > $bake
change() { cp $bake old; sed -i "$1" $bake; ! cmp -s old $bake || { echo "no such line: $1"; exit 99; }; }
export MIOS_USR_DIR="$DIR/lib" MIOS_SHARE_DIR="$DIR/a share"
export MIOS_DESKTOP_FLATPAKS=fedora:org.gnome.Epiphany,com.google.ChromeDev
# No extra data here, so the host's kernel settings stay as they are mounted.
printf '#!/bin/sh\necho rw\n' > bin/findmnt; chmod +x bin/findmnt
# A new system without Fedora's remote, which offers the runtime on this branch.
fresh() {
    export FRESH=$1 MIOS_DESKTOP_FLATPAKS=fedora:org.gnome.Epiphany,fedora:org.gnome.Other
    export MIOS_DESKTOP_RUNTIME_PRESEED=fedora:org.fedoraproject.Platform
}
"#;
const BAKED: &str = r#"
bash $bake 2>&1; code=$?
cat log lib/state/flatpak-bake.env 2>/dev/null
if [ -e pid ] && kill -0 "$(cat pid)" 2>/dev/null; then echo LEFT RUNNING; fi
exit $code"#;

/// What a choice or a fault does: ends well or badly | what is said and called, or never with "no" | the change.
const BAKES: &str = r#"
good | OK 2 refs installed, 0 failed & BAKE_INSTALLED=2 & flathub com.google.ChromeDev |
good | fedora org.gnome.Epiphany & OK 2 refs installed, 0 failed | export DBUS_SESSION_BUS_ADDRESS=unix:path=/none/bus
good | SKIP no Flatpaks selected | export MIOS_DESKTOP_FLATPAKS=
good | /a share/vendored/org.example.Local.flatpak | export MIOS_DESKTOP_FLATPAKS=org.example.Local
bad | no OCI authenticator on the bus | change 's/^            _start_oci_authenticator$/:/'
bad | require flatpak-oci-authenticator and gdbus | chmod -x bin/authenticator
bad | did not register on the private session bus | export NO_NAME=1; change 's/--timeout 15/--timeout 1/'
bad | bsdtar: planted diagnostic & ERROR 1 refs installed, 1 failed & BAKE_FAILED=1 | export BROKEN=ChromeDev
bad | --if-not-exists gnome-nightly | export MIOS_DESKTOP_FLATPAKS=gnome-nightly:org.gnome.Nautilus.Devel
good | fedora runtime/org.fedoraproject.Platform/x86_64/f45 & OK 2 refs installed, 0 failed | fresh f45
good | fedora runtime/org.fedoraproject.Platform/x86_64/f46 & OK 2 refs installed, 0 failed | fresh f46
good | runtime metadata unavailable; application install will decide & no fedora runtime/ & OK 2 refs installed, 0 failed | fresh f45; export NO_METADATA=1
good | Platform/x86_64/f45 install returned non-zero & OK 2 refs installed, 0 failed | fresh f45; export BROKEN=/f45
bad | ERROR 0 refs installed, 2 failed | fresh f45; export BROKEN='org.gnome.*'
bad | remote setup failed; application install will decide | fresh f45; export NO_ENABLE=1
"#;

fn bake() -> Check {
    needs(&["dbus-run-session", "dbus-send", "gdbus", "python3"])?;
    for [end, says, change] in rows(BAKES) {
        let t = Tree::new();
        t.program("flatpak", FLATPAK);
        t.program("authenticator", AUTHENTICATOR);
        let done = t.bash(&format!("{BAKE}{change}{BAKED}")).done()?;
        let told = format!("{says}: {change}: {}{}", done.out, done.err);
        assert_eq!(done.code == 0, end == "good", "{told}");
        for say in says.split(" & ") {
            let (wanted, say) = match say.strip_prefix("no ") {
                Some(say) if end == "good" => (false, say),
                _ => (true, say),
            };
            assert_eq!(done.out.contains(say), wanted, "{told}");
        }
        // Two apps that need one runtime install it once.
        assert!(done.out.matches("fedora runtime/").count() < 2, "{told}");
        let never = if end == "good" { "ERROR" } else { "\nOK " };
        lacks(&done.out, &["LEFT RUNNING", never])?;
    }
    let phases = setting(&["build", "phases", "list"]).as_array().unwrap();
    let mut phases = phases.iter().filter(|p| p["fatal"].as_bool() == Some(true));
    assert!(phases.any(|p| p["name"].as_str() == Some("flatpak-bake")));
    Ok(())
}

const MENU: &str = r#"cd "$DIR"
mkdir exports apps
touch exports/org.{App,Native,Custom,web-url-handler}.desktop apps/org.Native.desktop
ln -s "$DIR/exports/org.App.desktop" apps/org.App_flatpak.desktop
ln -s /mine apps/org.Custom.desktop
ln -s /mine-too apps/org.Custom_flatpak.desktop
sed -n -e "s|=/var/lib/flatpak/exports/share/applications|='$DIR/exports'|" \
    -e "s|=/usr/share/applications|='$DIR/apps'|" -e '/^FP_EXPORTS=/,$p' \
    "$REPO/usr/libexec/mios/mios-flatpak-init" > bridge
for round in 1 2; do
    bash -eu -c '_log() { :; }; . ./bridge' || exit
    find apps -name '*.desktop' -printf '%f>%l\n' | sort
done"#;

/// The entries after each round, and what each links to.
const ENTRIES: &str = "org.App.desktop>@/exports/org.App.desktop
org.Custom.desktop>/mine
org.Custom_flatpak.desktop>/mine-too
org.Native.desktop>
";

fn menu() -> Check {
    let t = Tree::new();
    let menu = t.bash(MENU).env("LC_ALL", "C").ok()?;
    assert_eq!(menu, t.fill(ENTRIES).repeat(2));
    Ok(())
}

const CATALOG: &str = r#"#!/bin/bash
echo "$*" >> "$DIR/log"
last="${!#}"
case "$1:${last,,}" in
    remote-info:com.spotify.client) ;;
    remote-info:*) exit 1 ;;
    search:*spotify*) printf 'com.spotify.Client\tSpotify\ncom.example.Skin\tSpotify Skin\n' ;;
    search:*notes*) printf 'a.b.One\tNotes\na.b.Two\tNotes\n' ;;
esac
"#;

fn by_name() -> Check {
    let cases = "com.spotify.Client | \nSpotify | \norg.spotify.flatpak | \nnotes | 2\norg.nothing.Here | 0";
    for [name, offers] in rows(cases) {
        let offers: Option<usize> = offers.parse().ok();
        let t = Tree::new();
        t.program("flatpak", CATALOG);
        // The script itself: the native program that replaces it has this test in its own crate.
        let tool = "MIOS_FLATPAK_NATIVE=/none usr/libexec/mios/mios-flatpak";
        let install = t.bash(&format!("{tool} install {name} --user"));
        let answer: serde_json::Value = serde_json::from_str(&install.done()?.out)?;
        let calls = t.get("log");
        let installs: Vec<&str> = calls.lines().filter(|l| l.starts_with("install")).collect();
        assert_eq!(answer["ok"], offers.is_none(), "{answer}");
        let offered = answer["did_you_mean"].as_array().map(Vec::len);
        assert_eq!(offered, offers, "{answer}");
        assert_eq!(installs.len(), offers.map_or(1, |_| 0), "{installs:?}");
        if offers.is_none() {
            assert_eq!(answer["id"], "com.spotify.Client");
            assert!(installs[0].ends_with(" com.spotify.Client"), "{installs:?}");
        }
    }
    Ok(())
}

const SURROUNDINGS: &str = r#"
export MIOS_TOML_ROOT=$DIR MIOS_VENDOR_TOML=$DIR/usr/share/mios/mios.toml
export MIOS_HOST_TOML=/none MIOS_USER_TOML=/none XDG_DATA_HOME=$DIR/data
export DISPLAY=:fixture OPENAI_API_KEY=synthetic MIOS_CUSTOM_AGENT='custom agent value'
"#;
/// Settings with 7000 generated names, more than a sandbox's argument list can carry.
fn big_settings() -> Fallible<Tree> {
    let t = Tree::new();
    let mut launch = setting(&["desktop", "launch"]).as_table().unwrap().clone();
    launch.insert("scope_program".into(), "/none".into());
    let key = |i| format!("key{i} = 'value{i}'\n");
    let keys: String = (0..7000).map(key).collect();
    let rest = r#"[ai]
endpoint = "http://configured.invalid/v1"
[env]
MIOS_EXPLICIT_APP = "operator value"
[desktop.hyprland]
session_env_keep = ["MIOS_AI_ENDPOINT"]
[desktop.launch]"#;
    let all = format!("[build_data]\n{keys}{rest}\n{launch}");
    t.put("usr/share/mios/mios.toml", &all);
    let prepare = r#"cd "$DIR"
mkdir -p bin data/applications
printf 'MIOS_BUILD_DATA_KEY0\ninvalid-name\n7INVALID\n' > usr/share/mios/referenced_names.txt
native='#!/bin/sh\nexec bash "%s/tools/lib/native.sh"'
printf "$native mios-gen \"\$@\"\n" "$REPO" > bin/mios-gen
printf "$native mios-resolver --root '%s' \"\$@\"\n" "$REPO" "$DIR" > bin/mios-resolver
printf '#!/bin/sh\nenv > "$DIR/part" && mv "$DIR/part" "$DIR/seen"\n' > bin/probe
chmod +x bin/*
printf '[Desktop Entry]\nType=Application\nName=Probe\nExec=%s\n' "$DIR/bin/probe" \
    > data/applications/probe.desktop
mios-resolver --emit=shell > shell && mios-resolver --emit=login-shell > login"#;
    t.bash(&format!("{SURROUNDINGS}{prepare}")).ok()?;
    Ok(t)
}
/// The environment the probe gets when this script starts it.
fn seen(t: &Tree, script: &str) -> Fallible<String> {
    let wait = "for i in $(seq 200); do cat $DIR/seen 2>/dev/null && break; sleep 0.05; done";
    let script = format!("{SURROUNDINGS}rm -f $DIR/seen\n({script}) || exit\n{wait}");
    let done = t.bash(&script).done()?;
    if done.code != 0 || !done.err.is_empty() {
        return Err(format!("{script}: {} {}", done.code, done.err).into());
    }
    Ok(done.out)
}
/// Few names, and every one the app or the user needs.
fn small(env: &str) -> Check {
    assert!(env.lines().count() < 100, "{} names", env.lines().count());
    lacks(env, &["DATA_KEY6999=", "DATA_KEY1="])?;
    has_lines(env, KEPT)
}
const KEPT: &str = "MIOS_BUILD_DATA_KEY0=value0
MIOS_EXPLICIT_APP=operator value
MIOS_AI_ENDPOINT=http://configured.invalid/v1
MIOS_CUSTOM_AGENT=custom agent value
OPENAI_API_KEY=synthetic
DISPLAY=:fixture";
/// The shell keeps every setting even when its programs do not get them.
const PROBE: &str = r#"test "$MIOS_BUILD_DATA_KEY6999" = value6999 && probe"#;

fn login() -> Check {
    let t = big_settings()?;
    let userenv = "usr/lib/mios/userenv.sh";
    let full = format!("MIOS_USERENV_SCOPE=full . {userenv}");
    let scoped = format!("MIOS_USERENV_SCOPE=login . {userenv}");
    for script in [". $DIR/shell", &full] {
        let env = seen(&t, &format!("{script}; {PROBE}"))?;
        assert!(env.lines().count() > 7000, "{script}");
        has(&env, &["MIOS_CUSTOM_AGENT="])?;
    }
    for script in [". $DIR/shell; . $DIR/login", &scoped] {
        small(&seen(&t, &format!("{script}; {PROBE}"))?)?;
    }
    let calls = "MIOS_USERENV_SCOPE=login . \"$_ue\"";
    assert_eq!(text("etc/profile.d/50-mios.sh").matches(calls).count(), 2);
    Ok(())
}

fn zsh_login() -> Check {
    needs(&["zsh"])?;
    // zsh has no `export -n`; a login printed one error for each name.
    let script = r#"zsh -f -c '
emulate ksh
mios-resolver() { cat $DIR/login; }
export MIOS_USERENV_SCOPE=login MIOS_BUILD_DATA_KEY1=old
. usr/lib/mios/userenv.sh
"#;
    small(&seen(&big_settings()?, &format!("{script}{PROBE}'"))?)
}

fn app_environment() -> Check {
    let t = big_settings()?;
    let own = ". $DIR/shell; export MIOS_BUILD_DATA_KEY2='caller override'";
    let direct = "mios-gen application-exec --root $DIR --";
    let desktop =
        "usr/libexec/mios/mios-desktop-launch launch $DIR/data/applications/probe.desktop";
    for start in [&format!("{direct} probe"), &format!("{desktop} >/dev/null")] {
        let env = seen(&t, &format!("{own}; {start}"))?;
        small(&env)?;
        has_lines(&env, "MIOS_BUILD_DATA_KEY2=caller override")?;
    }
    fs::remove_file(t.at("usr/share/mios/referenced_names.txt"))?;
    let app = format!("{direct} echo started");
    for command in [&app, "mios-resolver --emit=login-shell"] {
        let run = t.bash(&format!("{SURROUNDINGS}{command}"));
        lacks(&run.refused("runtime environment catalog")?, &["started"])?;
    }
    Ok(())
}

fn outlive() -> Check {
    let t = big_settings()?;
    let app = r#"#!/bin/sh
until [ -e "$DIR/go" ]; do sleep 0.05; done
i=0; while [ $i -lt 10000 ]; do echo "out $i"; echo "err $i" >&2; i=$((i+1)); done
echo written > "$DIR/part"; mv "$DIR/part" "$DIR/seen"
"#;
    t.program("probe", app);
    let launch = |entry: &str| {
        let command = format!("usr/libexec/mios/mios-desktop-launch launch {entry}");
        t.bash(&format!("{SURROUNDINGS}{command}"))
    };
    // This ends only if the app holds none of the launcher's pipes; they are closed before it writes.
    launch("$DIR/data/applications/probe.desktop").ok()?;
    assert!(!t.at("seen").exists());
    assert_eq!(seen(&t, "touch $DIR/go")?, "written\n");
    launch("/none/app.desktop").refused("desktop-dispatch")?;
    launch("").refused("Usage")?;
    let program = setting(&["desktop", "launch"])["desktop_launcher_program"].as_str();
    assert_eq!(program, Some("/usr/libexec/mios/mios-desktop-launch"));
    Ok(())
}

const PROFILES: &str = r#"cd "$DIR"
mkdir -p usr/libexec/mios bin .var/app/app.zen_browser.zen/.zen/own .mozilla/firefox/own
for profiles in .var/app/app.zen_browser.zen/.zen .mozilla/firefox; do
    printf '[Profile0]\nPath=own\nIsRelative=1\n[Profile1]\nPath=deleted\nIsRelative=1\n' > $profiles/profiles.ini
done
ln -s "$REPO/usr/share" usr/share
cp "$REPO/usr/libexec/mios/mios-flatpak-run" usr/libexec/mios/
printf '#!/bin/sh\nexec bash "%s/tools/lib/miosd.sh" mios-theme-render "$@"\n' "$REPO" \
    > usr/libexec/mios/mios-theme-render
printf '#!/bin/sh\necho "$* out:$(readlink /proc/$$/fd/1) err:$(readlink /proc/$$/fd/2)" > "$DIR/log"\n' > bin/mios-gen
chmod +x bin/* usr/libexec/mios/*"#;
const START: &str = r#"export HOME=$DIR MIOS_TOML_ROOT=$REPO MIOS_VENDOR_TOML=$REPO/usr/share/mios/mios.toml
unset TERM
MIOS_AI_ENDPOINT=https://elsewhere.invalid/v1 $DIR/usr/libexec/mios/mios-flatpak-run --branch=x "$APP" | cat
sed "s|$REPO|REPO|" $DIR/log"#;

fn adapter() -> Check {
    let t = Tree::new();
    t.bash(PROFILES).ok()?;
    let start = |app: &str| -> Check {
        // Nobody may be left to read the pipes, so the app must not have them.
        let call = format!(
            "application-exec --root REPO -- /usr/bin/flatpak run --branch=x {app} \
             out:/dev/null err:/dev/null\n"
        );
        assert_eq!(t.bash(START).env("APP", app).ok()?, call);
        Ok(())
    };
    let css = ".var/app/app.zen_browser.zen/.zen/own/chrome/userChrome.css";
    let prefs = ".var/app/app.zen_browser.zen/.zen/own/user.js";
    start("org.gnome.Epiphany")?;
    assert!(!t.at(css).exists(), "another app's start themed Zen");
    start("app.zen_browser.zen")?;
    has(&t.get(css), &["BEGIN MiOS managed theme"])?;
    has(&t.get(prefs), &["zen.view.compact.enable-at-"])?;
    lacks(&t.get(prefs), &["elsewhere.invalid"])?;
    // A themed profile keeps the user's changes; an old theme is replaced.
    t.put(prefs, "// mine\n");
    start("app.zen_browser.zen")?;
    assert_eq!(t.get(prefs), "// mine\n");
    t.put(css, &t.get(css).replacen('{', "{ /* old */", 1));
    start("app.zen_browser.zen")?;
    lacks(&t.get(css), &["/* old */"])?;
    let mut firefox = fs::read_dir(t.at(".mozilla/firefox/own"))?;
    assert!(firefox.next().is_none(), "Zen's theme went to Firefox");
    for tool in "flatpak-launch mios-flatpak-preflight mios-hermes-browser mios-launch".split(' ') {
        let script = text(&format!("usr/libexec/mios/{tool}"));
        has(script, &["/usr/libexec/mios/mios-flatpak-run"])?;
        lacks(script, &["setsid flatpak run"])?;
    }
    Ok(())
}

/// GTK4 apps crash on a WSL guest's software Vulkan, and an app may start without a login shell.
fn wsl_drawing() -> Check {
    let dir = tempfile::tempdir()?;
    stand_in(dir.path(), "mios-gen", "#!/bin/sh\nexec env\n");
    let version = dir.path().join("version");
    let (wsl, metal) = ("6.18-microsoft-standard-WSL2", "6.18-300.fc45");
    let software = ["GSK_RENDERER=cairo", "LIBGL_ALWAYS_SOFTWARE=1"];
    let gsk = "GSK_RENDERER";
    for (kernel, set, wanted, unwanted) in [
        (wsl, "", &software[..], &[][..]),
        (metal, "", &[], &[gsk, "LIBGL_ALWAYS_SOFTWARE"]),
        (wsl, "MIOS_GPU_HARDWARE=1", &[], &[gsk]),
        (wsl, "GSK_RENDERER=gl", &["GSK_RENDERER=gl\n"], &[]),
    ] {
        write(&version, &format!("Linux version {kernel}"));
        let start = format!("{set} exec sh usr/libexec/mios/mios-flatpak-run org.example.App");
        let env = run("bash")
            .args(["-c", &start])
            .path_first(dir.path())
            .env("HOME", dir.path())
            .env("MIOS_PROC_VERSION", &version)
            .env("MIOS_KEEP_STDIO", "1")
            .ok()?;
        has(&env, wanted)?;
        lacks(&env, unwanted)?;
    }
    Ok(())
}

const PORTAL: &str = "mios-portal";
const WEB: [&str; 4] = [
    "application/xhtml+xml",
    "text/html",
    "x-scheme-handler/http",
    "x-scheme-handler/https",
];

/// MiOS-Portal alone opens web pages, takes the link, and claims nothing else.
fn web_only(desktop: &Table) -> Check {
    let launchers = desktop["launchers"].as_table().unwrap();
    for (name, launcher) in launchers {
        let types = launcher.get("mime_type").and_then(Value::as_str);
        let mut types: Vec<_> = types.unwrap_or("").split_terminator(';').collect();
        types.sort_unstable();
        if name == PORTAL && types != WEB {
            return Err(format!("the portal must take web types only: {types:?}").into());
        }
        if name != PORTAL && types.iter().any(|t| WEB.contains(t)) {
            return Err(format!("{name} also takes web types").into());
        }
    }
    let program = launchers[PORTAL]["exec_cmd"].as_str().unwrap();
    if !program.ends_with(" %u") {
        return Err("the portal gets no link".into());
    }
    let named = desktop["default_applications"]["launchers"].to_string();
    if named != format!("[{PORTAL:?}]") {
        return Err(format!("default applications: {named}").into());
    }
    Ok(())
}

/// The reason a changed setting is refused for | the setting, below [desktop] | its new value.
const PLANTS: &str = r#"
web types only | launchers mios-portal mime_type | "text/html;x-scheme-handler/http;"
web types only | launchers mios-portal mime_type | "$WEB;x-scheme-handler/mailto;"
web types only | launchers mios-portal mime_type | "$WEB;application/pdf;"
gets no link | launchers mios-portal exec_cmd | "/usr/bin/mios-portal"
also takes web types | launchers mios-configurator mime_type | "text/html;"
default applications | default_applications launchers | ["mios-configurator", "mios-portal"]
default applications | default_applications launchers | ["mios-portal", "mios-configurator"]
"#;

fn one_browser() -> Check {
    let desktop = setting(&["desktop"]).as_table().unwrap();
    web_only(desktop)?;
    for [why, path, value] in rows(PLANTS) {
        let mut broken = desktop.clone();
        let (path, key) = path.rsplit_once(' ').unwrap();
        let new = format!("new = {value}").replace("$WEB", &WEB.join(";"));
        let new: Table = new.parse()?;
        let table = path
            .split(' ')
            .fold(&mut broken, |table, key| table[key].as_table_mut().unwrap());
        table.insert(key.into(), new["new"].clone());
        has(&web_only(&broken).unwrap_err().to_string(), &[why])?;
    }
    let names =
        "desktop.portal.launcher desktop.portal.gecko.binary aliases.browser mios-find.aliases.web";
    for path in names.split(' ') {
        let path: Vec<&str> = path.split('.').collect();
        assert_eq!(setting(&path).as_str(), Some(PORTAL), "{path:?}");
    }
    let word = |table: &'static Value, key: &str| table.get(key).and_then(Value::as_str);
    assert!(word(setting(&["browser"]), "default").is_none_or(|own| own == PORTAL));
    let kind = |list, key, name| {
        let list = setting(&["desktop", list]).as_array().unwrap().iter();
        list.filter(move |entry| word(entry, key) == Some(name))
    };
    assert!(kind("app_types", "type", "browser").next().is_some());
    for entry in kind("app_types", "type", "browser") {
        let app = word(entry, "linux_default").or(word(entry, "default"));
        assert_eq!(app, Some(PORTAL), "{entry}");
    }
    // The portal is no Flatpak. Other browsers are installed, and none of them is a default.
    let mut others = kind("apps", "role", "browser");
    assert!(others.all(|a| a["default"].as_bool() == Some(false) && word(a, "id") != Some(PORTAL)));
    let apps = desktop["flatpaks"].to_string();
    for id in ["org.gnome.Epiphany", "com.google.ChromeDev"] {
        assert!(kind("apps", "id", id).any(|app| word(app, "role") == Some("browser")));
        has(&apps, &[id])?;
    }
    // Zen is retired: nothing installs, lists or starts it.
    let zen = "app.zen_browser.zen";
    assert!(
        kind("apps", "id", zen).next().is_none() && desktop["launchers"].get("mios-zen").is_none()
    );
    lacks(&apps, &[PORTAL, "org.chromium.Chromium", zen])
}

const RESOLVERS: &str = r#"
export MIOS_TOML_ROOT=$REPO MIOS_HOST_TOML=/none MIOS_HOST_TOML_D=/none MIOS_USER_TOML=/none
export MIOS_USER_TOML_D=/none MIOS_RESOLVER_NATIVE=0 MIOS_DB_AUTHORITATIVE=0
tools=usr/libexec/mios
$tools/mios-app-type browser
# One function of a script, run under the script's own name so it finds its tree.
one() { bash -c "$(sed -n "/^$2() {/,/^}/p" "$tools/$1")
$2 \"\$@\"" "$tools/$1" "${@:3}"; }
for asked in browser browsers web 'zen browser'; do one mios-launch _alias_resolve "$asked"; done
for mode in tab private; do one mios-open-url _browser_flag mios-portal $mode; done
mkdir "$DIR/bin"
printf '#!/bin/sh\nexec bash "%s/usr/libexec/mios/mios-app-type" "$@"\n' "$REPO" > "$DIR/bin/mios-app-type"
printf '#!/bin/sh\necho "Flags: --new-tab"\n' > "$DIR/bin/mios-browser"
printf '#!/bin/sh\nprintf "[%%s]" "$@" > "$DIR/log"\n' > "$DIR/bin/mios-gui"
printf '#!/bin/sh\nexit 1\n' > "$DIR/bin/mios-windows"
chmod +x "$DIR"/bin/*
$tools/mios-open-url https://example.invalid/page 2>"$DIR/err"
# Exit 3: started, but nothing proved which page it shows.
echo "exit $?"
grep -m1 trying "$DIR/err"
cat "$DIR/log""#;

const RESOLVED: &str =
    "mios-portal mios-portal mios-portal mios-portal zen --new-tab --private-window \
    JSON exit 3 [mios-open-url] trying browser: mios-portal \
    [mios-portal][--new-tab][https://example.invalid/page]";

fn tools_open() -> Check {
    let out = Tree::new().bash(RESOLVERS).ok()?;
    let json = out.lines().nth(7).unwrap();
    let answer: serde_json::Value = serde_json::from_str(json)?;
    assert_eq!(answer["target"], PORTAL);
    assert_eq!(answer["navigation_verified"], false);
    assert_eq!(out.replace(json, "JSON").replace('\n', " "), RESOLVED);
    Ok(())
}

const OTHER: &str = "text/xml application/xml application/rss+xml application/rdf+xml application/pdf x-scheme-handler/mailto";
/// A list that makes this app the default for web pages.
fn rival(app: &str) -> String {
    let rules = WEB.map(|kind| format!("{kind}={app}.desktop;\n"));
    format!("[Default Applications]\n{}", rules.concat())
}
/// The shipped entries and lists in a session that also has other browsers and Fedora's own lists.
fn session() -> Fallible<Tree> {
    let mut paths = files(r"^usr/share/applications/.*\.desktop$");
    paths.push("usr/share/mios/mios.toml");
    let t = Tree(tree(&paths));
    let render = "bash tools/lib/native.sh mios-gen render-desktop --root $DIR";
    t.bash(render).ok()?;
    let [apps, exports] = ["usr/share/applications", "exports/applications"];
    let web = WEB.join(";");
    let zen = format!("{web};{}", OTHER.replace(' ', ";"));
    for (app, types) in [("app.zen_browser.zen", &zen), ("org.gnome.Epiphany", &web)] {
        let head = format!("[Desktop Entry]\nType=Application\nName={app}\nExec=/bin/true %u");
        let entry = format!("{head}\nMimeType={types};\n");
        t.put(&format!("{exports}/{app}.desktop"), &entry);
    }
    let list = rival("app.zen_browser.zen");
    t.put(&format!("{apps}/mimeapps.list"), &list);
    let list = rival("org.gnome.Epiphany");
    t.put(&format!("{apps}/gnome-mimeapps.list"), &list);
    for folder in [apps, exports] {
        let mut cache = String::from("[MIME Cache]\n");
        for path in fs::read_dir(t.at(folder))?.map(|entry| entry.unwrap().path()) {
            let name = path.file_name().unwrap().to_str().unwrap();
            if name.ends_with(".list") {
                continue;
            }
            let entry = fs::read_to_string(&path)?;
            let program = unit_values(&entry, "Desktop Entry", "Exec").join("\n");
            assert!(!program.is_empty() && !program.contains('\n'), "{name}");
            if name == "mios-portal.desktop" {
                lacks(&entry, &["Hidden=true"])?;
                // The session skips an app without its program: check that one, use another here.
                let shipped = program.strip_prefix('/').ok_or("not an absolute path")?;
                let shipped = repo().join(shipped.trim_end_matches(" %u"));
                assert!(fs::metadata(shipped)?.permissions().mode() & 0o111 != 0);
                write(&path, &entry.replace(&program, "/bin/true %u"));
            }
            let types = unit_values(&entry, "Desktop Entry", "MimeType").concat();
            for kind in types.split_terminator(';') {
                cache += &format!("{kind}={name};\n");
            }
        }
        t.put(&format!("{folder}/mimeinfo.cache"), &cache);
    }
    let list = text("etc/xdg/mimeapps.list");
    assert_eq!(t.get("etc/xdg/mimeapps.list"), list);
    let rules: Vec<_> = list.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(rules.join("\n") + "\n", rival(PORTAL));
    Ok(t)
}

/// Prints "DESKTOP TYPE APP" for every type each desktop opens with the wrong app.
const PICKS: &str = r#"
export XDG_CONFIG_HOME=$DIR/config XDG_DATA_HOME=$DIR/data XDG_CONFIG_DIRS=$DIR/etc/xdg
export XDG_DATA_DIRS=$DIR/exports:$DIR/usr/share
for XDG_CURRENT_DESKTOP in none GNOME Hyprland; do
    export XDG_CURRENT_DESKTOP
    for type in $WEB $OTHER; do
        case $TOOL in
            gio) app=$(gio mime $type 2>/dev/null | sed -n '1s/.*: //p') ;;
            *) app=$(xdg-mime query default $type) ;;
        esac
        case " $WEB " in *" $type "*) want=mios-portal ;; *) want=app.zen_browser.zen ;; esac
        [ "$app" = $want.desktop ] || echo "$XDG_CURRENT_DESKTOP $type ${app%.desktop}"
    done
done"#;

/// The list added to /etc/xdg | what it holds | the type that then opens the wrong app, and where.
const LISTS: &str = "
mimeapps | nothing | Hyprland x-scheme-handler/https app.zen_browser.zen
mimeapps | zen | none x-scheme-handler/https app.zen_browser.zen
gnome-mimeapps | zen | GNOME x-scheme-handler/https app.zen_browser.zen
hyprland-mimeapps | zen | Hyprland x-scheme-handler/https app.zen_browser.zen
mimeapps | mailto | none x-scheme-handler/mailto mios-portal
";

fn links(tool: &str) -> Check {
    needs(&[tool])?;
    let wrong = |t: &Tree| {
        let run = t.bash(PICKS).env("WEB", WEB.join(" "));
        run.env("OTHER", OTHER).env("TOOL", tool).ok()
    };
    assert_eq!(wrong(&session()?)?, "");
    // A second list would win in its desktop, as LISTS shows.
    let shipped = files(r"^etc/xdg/.*mimeapps\.list$");
    assert_eq!(shipped, ["etc/xdg/mimeapps.list"]);
    for [list, content, says] in rows(LISTS) {
        let content = match content {
            "zen" => rival("app.zen_browser.zen"),
            "mailto" => rival(PORTAL) + "x-scheme-handler/mailto=mios-portal.desktop;\n",
            _ => String::new(),
        };
        let broken = session()?;
        broken.put(&format!("etc/xdg/{list}.list"), &content);
        has(&wrong(&broken)?, &[says])?;
    }
    Ok(())
}

/// Lines that start a session bus with the caller's environment. Such a bus starts a second document portal,
/// which unmounts the user's own (src/mios-rs/mios-tests/src/theme_and_apps/portal.rs shows it).
fn unsafe_buses(source: &str) -> Vec<usize> {
    let bus = r#"['"]dbus-daemon['"]\s*,\s*['"]--session['"]|.{0,6}['"]dbus-run-session['"]"#;
    let bus = regex::Regex::new(bus).unwrap();
    let env = regex::Regex::new(r"\benv\s*=").unwrap();
    let lines: Vec<&str> = source.lines().collect();
    let has_env = |from: usize| {
        let mut depth = 0;
        for line in lines[from..].iter().take(8) {
            let count = |brackets: [char; 2]| line.matches(brackets).count() as i32;
            depth += count(['(', '[']) - count([')', ']']);
            if env.is_match(line) || depth <= 0 {
                return env.is_match(line);
            }
        }
        false
    };
    let unsafe_at = |&n: &usize| {
        let start = bus.find(lines[n - 1]).map(|found| found.as_str());
        start.is_some_and(|start| !start.starts_with("which(")) && !has_env(n - 1)
    };
    (1..=lines.len()).filter(unsafe_at).collect()
}

fn private_buses() -> Check {
    let safe = "Popen(['dbus-run-session', '--', 'bwrap',\n    '--bind', '/', '/'],\n    env=renv)";
    let named = "tool = shutil.which('dbus-run-session')";
    assert!(unsafe_buses(safe).is_empty() && unsafe_buses(named).is_empty());
    assert_eq!(unsafe_buses("sh(['dbus-run-session', 'true'])"), [1]);
    let shared = "\nr = sh(['dbus-daemon', '--session', '--fork',\n    '--address=unix:path=x'])";
    assert_eq!(unsafe_buses(shared), [2]);
    for path in files(r"^(tests|tools|usr/libexec/mios|src/mios-rs)/.*\.py$") {
        // A file that is deleted but not committed yet is still listed.
        let found = unsafe_buses(&fs::read_to_string(repo().join(path)).unwrap_or_default());
        assert!(found.is_empty(), "{path}: lines {found:?}");
    }
    Ok(())
}

fn agent_browser() -> Check {
    let t = Tree::new();
    let argv = "#!/bin/sh\nprintf '%s\\n' \"$@\"\n";
    t.program("dbus-run-session", argv);
    let start = r#"export HERMES_BROWSER_PROFILE_DIR=$DIR/p HERMES_BROWSER_LOG=$DIR/log
BLADE_D=$DIR usr/libexec/mios/mios-hermes-browser start"#;
    for (chosen, app) in [("", "com.google.ChromeDev"), ("org.x.Y", "org.x.Y")] {
        let argv = t.bash(start).env("HERMES_BROWSER_APP_ID", chosen).ok()?;
        has_lines(
            &argv,
            &format!("--remote-debugging-address=127.0.0.1\n{app}"),
        )?;
    }
    Ok(())
}

fn permissions() -> Check {
    let profile = "usr/share/flatpak/overrides/global";
    let set = |section, key| format!(";{}", unit_values(text(profile), section, key).concat());
    has(&set("Context", "sockets"), &[";!x11;", ";wayland;"])?;
    has(&set("Context", "filesystems"), &[";!host;"])?;
    let host = set("Session Bus Policy", "org.freedesktop.Flatpak");
    has(&host, &[";none"])?;
    has(text("automation/51-hardening.sh"), &[profile])
}

fn portal_restart() -> Check {
    let unit = "usr/lib/systemd/user/xdg-document-portal.service.d/10-mios-restart.conf";
    let set = |key| unit_values(text(unit), "Service", key);
    assert_eq!(text(unit).matches("\n[").count(), 1);
    assert_eq!(set("Restart"), ["on-failure"]);
    assert!(set("RestartSec")[0].parse::<f64>()? >= 1.0);
    Ok(())
}

fn shim() -> Check {
    let t = Tree::new();
    let native = "#!/bin/sh\nprintf '%s|' \"$@\"\nexit 3\n";
    let native = stand_in(t.0.path(), "native", native);
    let shim = run("usr/libexec/mios/flatpaks-manage.sh").env("MIOS_FLATPAKS_BIN", native);
    let done = shim.args(["add", "flathub", "a b"]).done()?;
    assert_eq!((done.code, done.out.as_str()), (3, "add|flathub|a b|"));
    Ok(())
}

pub const CASES: &[Case] = &[
    ("the image build bakes the chosen Flatpaks", bake),
    ("exported Flatpaks get one menu entry each", menu),
    ("an app installs by name if that is clear", by_name),
    ("mios flatpaks passes arguments and exit code", shim),
    ("a login gives programs few names", login),
    ("a zsh login gives programs few names", zsh_login),
    ("an app gets few names and the user's", app_environment),
    ("apps outlive the launcher and its pipes", outlive),
    ("Flatpaks start through one adapter", adapter),
    ("apps draw in software on a WSL guest", wsl_drawing),
    ("the agent browser is Chrome Dev", agent_browser),
    ("the settings name one default browser", one_browser),
    ("the tools open the default browser", tools_open),
    ("gio opens links in MiOS-Portal", || links("gio")),
    ("xdg-mime opens links there too", || links("xdg-mime")),
    ("Flatpaks get no X11 and no host files", permissions),
    ("test buses spare the user's portal", private_buses),
    ("the document portal restarts by itself", portal_restart),
];
