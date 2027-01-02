// AI-hint: The settings page and the configurator, as rows of the portal table: the page's own code runs in node, the launcher in bash with recording stand-ins.
// AI-related: src/mios-rs/mios-tests/src/portal.rs, src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/fixtures/portal/settings_page.mjs
use crate::support::*;
use serde_json::Value as Json;
use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    os::unix::fs::{chown, symlink, PermissionsExt},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use toml::{Table, Value};

const LAUNCH: &str = "usr/libexec/mios/mios-configurator-launch";
const HTML: &str = "usr/share/mios/configurator/mios.html";
const HOME: &str = "usr/share/mios/portal/home.js";

/// Runs one case of settings_page.mjs and returns what it prints.
fn page(case: &str) -> Result<String, Box<dyn Error>> {
    if !installed("node") {
        skip("node is not installed")?;
    }
    run("node")
        .args([
            "--no-warnings",
            "src/mios-rs/mios-tests/fixtures/portal/settings_page.mjs",
            case,
        ])
        .ok()
}

/// The places at which two settings files differ; 1 and 1.0 do.
fn different(old: &Table, new: &Table) -> Vec<String> {
    let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut found = Vec::new();
    for key in keys {
        match (old.get(key), new.get(key)) {
            (Some(Value::Table(a)), Some(Value::Table(b))) => {
                found.extend(different(a, b).iter().map(|p| format!("{key}.{p}")));
            }
            (a, b) if a != b => found.push(key.clone()),
            _ => {}
        }
    }
    found
}

/// Whether the page read this value as the machine does; it gives numbers and dates as written.
fn same(page: &Json, machine: &Value) -> bool {
    match (page, machine) {
        (Json::String(a), Value::String(b)) => a == b,
        (Json::Bool(a), Value::Boolean(b)) => a == b,
        (Json::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Json::Object(a), Value::Table(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|b| same(v, b)))
        }
        (Json::Object(a), b) => a["raw"]
            .as_str()
            .and_then(|raw| format!("v = {raw}").parse::<Table>().ok())
            .is_some_and(|read| read["v"] == *b),
        _ => false,
    }
}

/// Runs the launcher with recording stand-ins; curl finds no Portal the first time. `prepare` may make the token's folder first.
fn launch(
    tmp: &Path,
    prepare: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<Done, Box<dyn Error>> {
    const RECORD: &str = r#"#!/bin/sh
log="$REC_DIR/${0##*/}.log"
{ for a; do printf 'arg %s\n' "$a"; done; sed 's/^/in /'; echo end; } >>"$log"
"#;
    let (rec, runtime) = (tmp.join("rec"), tmp.join("run"));
    for name in ["miosd", "mios-open-url"] {
        stand_in(&rec, name, RECORD);
    }
    let answer = "[ $(grep -c '^end$' \"$log\") = 1 ] && printf 000 || printf 200\n";
    stand_in(&rec, "curl", &format!("{RECORD}{answer}"));
    fs::create_dir(&runtime)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;
    prepare(&runtime.join("mios"))?;
    run("bash")
        .args([LAUNCH])
        .path_first(&rec)
        .env("HOME", tmp)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("REC_DIR", &rec)
        .env("MIOS_MIOSD_BIN", rec.join("miosd"))
        .env("MIOS_PORTS_AGENT_PIPE", "18799")
        .limit(30)
        .done()
}
/// What a stand-in recorded, once it has finished `calls` times.
fn recorded(tmp: &Path, name: &str, calls: usize) -> Result<String, Box<dyn Error>> {
    let (path, start) = (tmp.join(format!("rec/{name}.log")), Instant::now());
    loop {
        let log = fs::read_to_string(&path).unwrap_or_default();
        if log.lines().filter(|l| *l == "end").count() >= calls {
            return Ok(log);
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!("{name} was not called {calls} times:\n{log}").into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}
fn folder(path: &Path, mode: u32) -> std::io::Result<()> {
    fs::create_dir(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}
/// The launcher must write no token into this folder and call nobody.
fn launch_refused(prepare: impl Fn(&Path) -> std::io::Result<()>) -> Check {
    let tmp = tempfile::tempdir()?;
    let done = launch(tmp.path(), prepare)?;
    assert_ne!(done.code, 0);
    has(&done.err, &["refusing"])?;
    assert!(!tmp.path().join("run/mios/portal-token").exists());
    assert!(!tmp.path().join("rec/curl.log").exists());
    Ok(())
}

fn reads_as_the_machine() -> Check {
    let read: Json = serde_json::from_str(&page("as_read")?)?;
    let read = read.as_object().unwrap();
    assert_eq!(read.len(), settings().len());
    for (key, value) in settings() {
        let read = read.get(key).ok_or("a table is missing")?;
        assert!(same(read, value), "{key} is read differently");
    }
    Ok(())
}

fn saves_only_the_change() -> Check {
    let text: String = serde_json::from_str(&page("edited")?)?;
    let new: Table = text.parse()?;
    assert_eq!(
        different(settings(), &new),
        [
            "brand_new",
            "desktop.hyprland.monitors.DP-9",
            "desktop.scaling.max_scale",
            "identity.hostname",
            "keybindings.global.bindings",
            "locale.timezone",
            "security.licensing.replacements.bootloader.upstream"
        ]
    );
    assert_eq!(new["identity"]["hostname"].as_str(), Some("neu \"x\" \\ ä"));
    assert!(new["desktop"]["scaling"]["max_scale"].is_float());
    let comments = |text: &str| text.matches("\n#").count();
    assert!(
        comments(&text) + 40 >= comments(crate::support::text("usr/share/mios/mios.toml")),
        "the comments stay"
    );
    Ok(())
}

fn saves_staged_settings() -> Check {
    let text: String = serde_json::from_str(&page("staged_save")?)?;
    assert_eq!(different(settings(), &text.parse()?), ["identity.hostname"]);
    Ok(())
}

fn one_settings_page() -> Check {
    let parts: &[&str] = &[
        "// ---- settings.ts",
        "// ---- setpage.ts",
        "// ---- styles.ts",
        "// ---- toml.ts",
    ];
    for (path, wanted, unwanted) in [
        (HTML, parts, ""),
        (HTML, &[">Open a file</button>"], ""),
        (HOME, parts, "/portal/configurator"),
        (HOME, &["view: mountSettings(box, store, toast)"], ""),
        ("build-mios.ps1", &["Open a file"], "Pick file"),
        (
            "installation/mios-install.sh",
            &["Open a file"],
            "Pick file",
        ),
        (
            "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py",
            &[],
            "MiosStatus",
        ),
    ] {
        has(text(path), wanted).map_err(|e| format!("{path}: {e}"))?;
        assert!(
            unwanted.is_empty() || !text(path).contains(unwanted),
            "{path}: {unwanted}"
        );
    }
    Ok(())
}

fn launcher_stages() -> Check {
    if !installed("python3") {
        return skip("python3 is not installed");
    }
    let (_, stage) = text(LAUNCH).split_once("<<'PY'").ok_or("no stage")?;
    let stage = stage
        .split_once('\n')
        .unwrap()
        .1
        .split_once("\nPY\n")
        .unwrap()
        .0;
    let mine = "[user]\nname = \"a</script>b\"\n";
    let tmp = tempfile::tempdir()?;
    write(&tmp.path().join("mios.toml"), mine);
    let made = tmp.path().join("page.html");
    run("python3")
        .args(["-", HTML])
        .args([&tmp.path().join("mios.toml"), &made])
        .input(stage)
        .ok()?;
    let made = fs::read_to_string(made)?;
    let head = made.split("</head>").next().unwrap();
    let staged = head
        .split("window.MIOS_BOOTSTRAP_TOML = ")
        .nth(1)
        .and_then(|s| s.split(";</script>").next());
    assert_eq!(serde_json::from_str::<String>(staged.unwrap())?, mine);
    lacks(staged.unwrap(), &["<"])
}

fn launcher_hides_token() -> Check {
    let tmp = tempfile::tempdir()?;
    let done = launch(tmp.path(), |_| Ok(()))?;
    assert_eq!(done.code, 0, "{}", done.err);
    let file = tmp.path().join("run/mios/portal-token");
    let token = fs::read_to_string(&file)?;
    assert_eq!(token.trim_matches(|c| "0123456789abcdef".contains(c)), "");
    assert_eq!(token.len(), 64);
    assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    let (miosd, curl) = (
        recorded(tmp.path(), "miosd", 1)?,
        recorded(tmp.path(), "curl", 2)?,
    );
    for line in miosd
        .lines()
        .chain(curl.lines())
        .filter(|l| l.starts_with("arg "))
    {
        assert!(!line.contains(&token) && line != "arg --token", "{line}");
    }
    has(
        &miosd,
        &[&format!("arg --token-file\narg {}\n", file.display())],
    )?;
    let header = format!("X-Portal-Token: {token}");
    assert_eq!(
        curl.lines()
            .filter(|l| l.starts_with("in ") && l.contains(&header))
            .count(),
        2
    );
    assert_eq!(
        curl.matches("end\n").count(),
        2,
        "it asks, starts miosd and asks again"
    );
    lacks(text(LAUNCH), &["$RANDOM"])
}

fn launcher_refuses_folder() -> Check {
    launch_refused(|dir| folder(dir, 0o755))?;
    launch_refused(|dir| {
        folder(&dir.with_file_name("other"), 0o700)?;
        symlink("other", dir)
    })
}

fn launcher_refuses_owner() -> Check {
    let theirs = tempfile::tempdir()?;
    if chown(theirs.path(), Some(65534), Some(65534)).is_err() {
        return skip("only root can give a folder away");
    }
    launch_refused(|dir| {
        folder(dir, 0o700)?;
        chown(dir, Some(65534), Some(65534))
    })
}

/// The rows: a case of settings_page.mjs, or a function here.
macro_rules! rows {
    (node { $($page:literal => $case:literal,)* } here { $($name:literal => $check:ident,)* }) => {
        &[$(($page, || page($case).map(drop)),)* $(($name, $check),)*]
    };
}
pub const CASES: &[Case] = rows! {
    node {
        "settings page: a person can click to every value" => "every_value",
        "settings page: a new setting appears by itself" => "new_setting",
        "settings page: it has what the Windows installation reads" => "windows",
        "settings page: settings that do not fit together are named" => "rules",
        "settings page: a graphics card has exactly one address" => "card_address",
        "settings page: every control gives back the value it shows" => "reads_back",
        "settings page: an entry keeps the type of its parts" => "entry_parts",
        "settings page: a shortcut shows every device and keeps what each holds" => "device_columns",
        "settings page: a screen can be turned and switched off" => "screen",
        "settings page: a hidden password is not shown, nor its placeholder saved" => "password",
        "settings page: ranges, choices and lists are checked first" => "checked",
        "settings page: the Portal gets the settings in use and the change" => "portal_save",
        "settings page: a refused save says why and loses nothing" => "portal_refusal",
        "settings file page: a person's file keeps all but the change" => "file_save",
        "status card: labels are written as text, at the answer's pace" => "status_card",
        "status card: any other answer hides it and is asked again" => "status_refused",
        "settings page: its description fits the settings file" => "description",
        "settings page: the shipped values are allowed by it" => "allowed",
        "settings file page: no network, no password, all settings" => "file_page",
        "status card: its script is built from its source, no markup" => "status_script",
    }
    here {
        "settings page: the text is read as the machine reads it" => reads_as_the_machine,
        "settings page: a save changes what was changed and nothing else" => saves_only_the_change,
        "settings file page: the settings an installer stages are changed as a whole" => saves_staged_settings,
        "the Portal, the file and the installers use the one settings page" => one_settings_page,
        "the launcher puts the settings in use into the page" => launcher_stages,
        "the launcher keeps the token out of every command line" => launcher_hides_token,
        "the launcher refuses a token folder that others can read or swap" => launcher_refuses_folder,
        "the launcher refuses a token folder that someone else owns" => launcher_refuses_owner,
    }
};
