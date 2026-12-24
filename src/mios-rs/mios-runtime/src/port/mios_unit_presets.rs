// AI-hint: Enables the units of the MiOS preset roster once per host, writes the login database's people as systemd-userdb records, and asks the daemon agent whether an app really launched.
// AI-related: usr/libexec/mios/mios-unit-presets, usr/libexec/mios/mios-userdb-render, usr/libexec/mios/mios-verify-launch
use crate::{
    shared::mios_people::{self, is_name, Database, OWNER_UID},
    support::{at, http, quiet_pipe, run, standard_flags, Json, Outcome},
};
use mios_resolver::{layers::resolve_tier_dirs, merge::deep_merge};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-unit-presets", unit_presets),
    ("mios-userdb-render", userdb_render),
    ("mios-verify-launch", verify_launch),
];

const PRESETS_DOC: &str = "Enable the units the MiOS presets enable, on an installed host.

  mios-unit-presets [--root DIR]

Each `enable` unit of usr/lib/systemd/{system,user}-preset/*mios*.preset is preset the first time
it is seen installed. var/lib/mios/presets records it with its [Install] section, so a later
`systemctl disable` stays, and a unit that an update moves to another target follows. Nothing is
ever disabled or started: an enabled unit starts at the next boot. The units of
[security.preset_hold] can lock the owner out, change disks or Secure Boot, or cut the network;
they are listed and left alone. Exit 1: a unit could not be preset, or no roster unit is
installed. Exit 3: the SSOT cannot be read, and nothing is changed.";

const USERDB_DOC: &str =
    "Makes the Linux name service (nss-systemd) resolve the people of the login database.

  mios-userdb-render            one pass: changes /etc/userdb only when [accounts].apply names \"userdb\"
  mios-userdb-render --check    prints what a pass would change, and changes nothing

Exit status: 0 done (or nothing to do), 4 the login database does not answer (nothing changes, records stay),
6 mios.toml cannot be read.";

const VERIFY_USAGE: &str = "usage: mios-verify-launch [-h] [--json] [--timeout TIMEOUT] app";

/// The vendor and host tiers, as only root writes them. The resolver's own merge skips a dangling link and
/// quotes the line that does not parse; here a broken layer stops the caller, and only its name is told.
fn base_view() -> Outcome<toml::Value> {
    let (vendor, vendor_d, host, host_d, ..) = resolve_tier_dirs(None);
    let mut data = toml::Value::Table(toml::Table::new());
    for (file, folder) in [(vendor, vendor_d), (host, host_d)] {
        let mut drop_ins: Vec<PathBuf> = files(&folder)
            .into_iter()
            .filter(|(name, _)| name.ends_with(".toml") && !name.starts_with('.'))
            .map(|(_, path)| path)
            .collect();
        drop_ins.insert(0, file);
        for path in drop_ins {
            if path.symlink_metadata().is_err() {
                continue;
            }
            let name = path.display();
            if !path.is_file() {
                return Err(format!("{name}: not a regular file").into());
            }
            let text =
                fs::read_to_string(&path).map_err(|e| format!("{name}: unreadable ({e})"))?;
            let layer = text
                .parse::<toml::Table>()
                .map_err(|_| format!("{name}: does not parse as TOML"))?;
            deep_merge(&mut data, layer.into());
        }
    }
    if data.as_table().is_some_and(toml::Table::is_empty) {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    Ok(data)
}

/// The entries of a folder by name; none when it cannot be listed.
fn files(folder: &Path) -> BTreeMap<String, PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect()
}

/// The strings of a list; None when it is no list of strings.
fn strings(value: Option<&toml::Value>) -> Option<Vec<String>> {
    value?.clone().try_into().ok()
}

fn unit_presets(args: &[String]) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags("mios-unit-presets", PRESETS_DOC, args) {
        return code;
    }
    let root = match args {
        [] => "/",
        // An empty --root= would mean the running system to systemctl.
        [flag, root] if flag == "--root" => {
            Some(root.as_str()).filter(|r| !r.is_empty()).unwrap_or(".")
        }
        _ => {
            println!("{PRESETS_DOC}");
            return if args[0] == "-h" { 0 } else { 2 };
        }
    };
    let hold = base_view().and_then(|data| {
        let units = strings(at(&data, "security.preset_hold.units"));
        Ok(units.ok_or("units is not a list of names")?)
    });
    let hold = match hold {
        Ok(hold) => hold,
        Err(error) => {
            eprintln!("[mios-unit-presets] [security.preset_hold] cannot be read -- nothing enabled: {error}");
            return 3;
        }
    };
    let root: PathBuf = Path::new(root).components().collect(); // without a trailing slash
    apply_presets(&root, &hold).unwrap_or_else(|error| {
        eprintln!("[mios-unit-presets] stopped: {error}");
        1
    })
}

/// The units the MiOS presets enable; the first line that names a unit decides, as in systemd.
fn roster(root: &Path, scope: &str) -> Outcome<Vec<String>> {
    let mut units: Vec<(String, bool)> = Vec::new();
    for (name, path) in files(&root.join(format!("usr/lib/systemd/{scope}-preset"))) {
        if !name
            .strip_suffix(".preset")
            .is_some_and(|stem| stem.contains("mios"))
        {
            continue;
        }
        for line in fs::read_to_string(&path)?.lines() {
            let mut words = line.split_whitespace();
            if let (Some(what @ ("enable" | "disable")), Some(unit)) = (words.next(), words.next())
            {
                if !units.iter().any(|known| known.0 == unit) {
                    units.push((unit.to_owned(), what == "enable"));
                }
            }
        }
    }
    units.retain(|unit| unit.1);
    Ok(units.into_iter().map(|unit| unit.0).collect())
}

/// What systemctl prints, or Err(its complaint) when it fails.
fn systemctl(root: &Path, scope: &str, args: &[&str]) -> Outcome<Result<String, String>> {
    let done = Command::new("systemctl")
        .arg(format!("--root={}", root.display()))
        .args((scope == "user").then_some("--global"))
        .args(args)
        .stdin(Stdio::inherit())
        .output()
        .map_err(|error| format!("systemctl: {error}"))?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok(if done.status.success() {
        Ok(text(&done.stdout))
    } else {
        Err(text(&done.stderr).trim().to_owned())
    })
}

/// {unit: enablement state} of every unit file under root.
fn installed(root: &Path, scope: &str) -> Outcome<Result<BTreeMap<String, String>, String>> {
    let listed = systemctl(
        root,
        scope,
        &["list-unit-files", "--no-legend", "--no-pager"],
    )?;
    let state = |row: &str| {
        let mut words = row.split_whitespace().map(str::to_owned);
        Some((words.next()?, words.next()?))
    };
    Ok(listed
        .map(|rows| rows.lines().filter_map(state).collect())
        .map_err(|error| format!("list-unit-files failed for {scope}: {error}")))
}

/// The settings of the unit's [Install] section: which targets start it.
fn install_section(root: &Path, scope: &str, unit: &str) -> Outcome<String> {
    let folders = ["etc", "usr/lib"].map(|top| root.join(top).join("systemd").join(scope));
    let Some(path) = folders.iter().map(|f| f.join(unit)).find(|p| p.is_file()) else {
        return Ok(String::new());
    };
    let text = fs::read_to_string(path)?.replace("\r\n", "\n");
    let section = text
        .split_once("\n[Install]\n")
        .map_or("", |(_, rest)| rest);
    let section = section.split("\n[").next().unwrap_or_default();
    let settings = section
        .lines()
        .filter(|l| l.contains('=') && !l.starts_with(['#', ';']));
    Ok(settings.map(|line| format!("{line}\n")).collect())
}

fn apply_presets(root: &Path, hold: &[String]) -> Outcome<i32> {
    let mut found = false;
    let (mut enabled, mut held, mut kept_off, mut failed) = (vec![], vec![], vec![], vec![]);
    for (scope, folder) in [("system", ""), ("user", "user")] {
        let before = match installed(root, scope)? {
            Ok(units) => units,
            Err(error) => {
                failed.push(error);
                continue;
            }
        };
        let seen = root.join("var/lib/mios/presets").join(folder);
        fs::create_dir_all(&seen)?;
        let mut preset = Vec::new();
        for unit in roster(root, scope)? {
            // A template has nothing to enable without an instance.
            let Some(state) = before.get(&unit).filter(|_| !unit.contains("@.")) else {
                continue;
            };
            found = true;
            let off = state == "disabled";
            if !off && state != "enabled" {
                continue;
            }
            if hold.contains(&unit) {
                if off {
                    held.push(unit);
                }
                continue;
            }
            let section = install_section(root, scope, &unit)?;
            let record = seen.join(&unit);
            if record.exists() && (off || fs::read_to_string(&record)? == section) {
                continue;
            }
            match systemctl(
                root,
                scope,
                &["preset", "--preset-mode=enable-only", "--", &unit],
            )? {
                Ok(_) => preset.push((unit, off, record, section)),
                Err(error) => failed.push(format!("{unit}: {error}")),
            }
        }
        if preset.is_empty() {
            continue;
        }
        let after = match installed(root, scope)? {
            Ok(units) => units,
            Err(error) => {
                failed.push(error);
                continue;
            }
        };
        for (unit, was_off, record, section) in preset {
            match after.get(&unit).map(String::as_str) {
                Some("enabled") => {
                    fs::write(record, section)?;
                    if was_off {
                        enabled.push(unit);
                    }
                }
                // A preset of the owner or the distribution that is read first may keep it off. It is
                // not recorded, so it is enabled once that preset is gone.
                Some("disabled") => kept_off.push(unit),
                state => failed.push(format!(
                    "{unit}: enablement was not confirmed after preset ({})",
                    state.unwrap_or("missing")
                )),
            }
        }
    }
    for (what, units) in [
        ("enabled, starting at the next boot", &enabled),
        (
            "left off ([security.preset_hold]); turn one on with systemctl enable --now",
            &held,
        ),
        ("kept off by another preset on this host", &kept_off),
    ] {
        if !units.is_empty() {
            println!("[mios-unit-presets] {what}: {}", units.join(" "));
        }
    }
    for line in &failed {
        eprintln!("[mios-unit-presets] not enabled: {line}");
    }
    if !found {
        let root = root.display();
        eprintln!("[mios-unit-presets] no MiOS preset roster unit is installed under {root}");
    }
    Ok(i32::from(!failed.is_empty() || !found))
}

fn userdb_render(args: &[String]) -> i32 {
    quiet_pipe();
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => {
            println!("{USERDB_DOC}");
            return if matches!(args, [flag] if flag == "-h" || flag == "--help") {
                0
            } else {
                2
            };
        }
    };
    let data = match base_view() {
        Ok(data) => data,
        Err(error) => {
            println!("mios.toml cannot be read ({error}): nothing changes");
            return 6;
        }
    };
    let (lines, status) = render(&data, check).unwrap_or_else(|error| {
        eprintln!("mios-userdb-render: {error}");
        (Vec::new(), 1)
    });
    for line in lines {
        println!("{line}");
    }
    status
}

fn render(data: &toml::Value, check: bool) -> Outcome<(Vec<String>, i32)> {
    let cfg = match mios_people::settings(data) {
        Ok(cfg) => cfg,
        Err(refused) => return Ok((vec![format!("{refused}: nothing changes")], 6)),
    };
    let Some(rows) = Database::own().read_rows() else {
        let why =
            "The login database does not answer or does not know the owner yet: nothing changes";
        return Ok((vec![why.into()], 4));
    };
    let path = |name: &str, default: &str| {
        PathBuf::from(std::env::var_os(name).unwrap_or_else(|| default.into()))
    };
    let userdb = path("MIOS_USERDB_DIR", "/etc/userdb");
    let state = path("MIOS_USERDB_STATE", "/var/lib/mios/accounts-userdb.json");
    let applies =
        strings(at(data, "accounts.apply")).is_some_and(|a| a.iter().any(|w| w == "userdb"));
    let groups = strings(at(data, "accounts.groups")).unwrap_or_default();
    let mut managed = load_state(&state);
    let local = logins()?;

    let mut want = BTreeMap::new();
    for row in &rows {
        let (Some(name), Some(&Json::Int(uid))) =
            (row.get("name").and_then(Json::as_str), row.get("uid"))
        else {
            continue;
        };
        let person = row.get("kind").and_then(Json::as_str) == Some("user")
            && row.get("enabled") == Some(&Json::Bool(true))
            && is_name(name)
            && row.get("os_targets").is_some_and(on_linux);
        let taken = uid == OWNER_UID
            || name == cfg.owner
            || ["root", "mios", "mios-sudo"].contains(&name)
            || (local.contains(name) && !managed.contains(name)) // the name service lists our own records too
            || cfg.reserved_prefixes.iter().any(|p| name.starts_with(p.as_str()));
        if person && !taken {
            want.insert(name.to_owned(), record(name, uid, row, &groups));
        }
    }
    let file = |name: &str| userdb.join(format!("{name}.user"));
    let same = |name: &str, text: &str| {
        let have = fs::read_to_string(file(name))
            .ok()
            .and_then(|t| Json::parse(&t).ok());
        managed.contains(name) && have.is_some_and(|have| have.pretty(2, true, true) == text)
    };
    let writes: Vec<_> = want
        .iter()
        .filter(|(name, text)| !same(name, text))
        .collect();
    let removes: Vec<_> = managed
        .iter()
        .filter(|n| !want.contains_key(*n))
        .cloned()
        .collect();
    let mut lines: Vec<_> = writes
        .iter()
        .map(|(name, _)| ("write", *name))
        .chain(removes.iter().map(|name| ("remove", name)))
        .map(|(what, name)| format!("{what} {}", file(name).display()))
        .collect();
    let steps = !lines.is_empty();
    if check || !applies {
        lines = lines.iter().map(|line| format!("would {line}")).collect();
        if steps && !check {
            lines.push("[accounts].apply does not name \"userdb\": only reporting".into());
        }
    } else if steps {
        if !userdb.is_dir() {
            // Never writable for others, whatever the umask: every record in it is a login.
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(&userdb)?;
        }
        for (name, text) in writes {
            replace(&file(name), &format!("{text}\n"), Some(0o644))?;
            managed.insert(name.clone());
        }
        for name in removes {
            fs::remove_file(file(&name)).or_else(|e| match e.kind() {
                ErrorKind::NotFound => Ok(()),
                _ => Err(e),
            })?;
            managed.remove(&name);
        }
        if let Some(folder) = state.parent() {
            fs::create_dir_all(folder)?;
        }
        let names = managed.into_iter().map(Json::Str).collect();
        let text = Json::Dict(vec![("managed".into(), Json::List(names))]).dumps(false, true);
        replace(&state, &text, None)?;
    }
    if !steps {
        lines.push("Nothing to change".into());
    }
    Ok((lines, 0))
}

fn on_linux(targets: &Json) -> bool {
    let linux = |name: &str| name.trim().trim_matches('"').eq_ignore_ascii_case("linux");
    match targets {
        Json::Str(text) => text.replace(['{', '}'], "").split(',').any(linux),
        Json::List(names) => names.iter().filter_map(Json::as_str).any(linux),
        _ => false,
    }
}

/// A systemd JSON user record. No password, and no administrator's group unless [accounts].groups names it.
fn record(name: &str, uid: i64, row: &Json, allowed: &[String]) -> String {
    let text = |value: &str| Json::Str(value.to_owned());
    let display = row
        .get("display")
        .and_then(Json::as_str)
        .filter(|d| !d.is_empty());
    let mut fields = vec![
        ("userName", text(name)),
        ("uid", Json::Int(uid)),
        ("gid", Json::Int(uid)),
        ("disposition", text("regular")),
        ("realName", text(display.unwrap_or(name))),
        ("homeDirectory", Json::Str(format!("/var/home/{name}"))),
        ("shell", text("/bin/bash")),
        ("locked", Json::Bool(true)), // no password is rendered; sign-in is by key or by sync
    ];
    if let Some(Json::List(groups)) = row.get("groups") {
        let mut groups: Vec<_> = groups.iter().filter_map(Json::as_str).collect();
        groups.retain(|group| allowed.iter().any(|a| a == group));
        groups.sort_unstable();
        if !groups.is_empty() {
            fields.push((
                "memberOf",
                Json::List(groups.into_iter().map(text).collect()),
            ));
        }
    }
    let fields = fields
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value));
    Json::Dict(fields.collect()).pretty(2, true, true)
}

/// Every login name of this machine. getent, because a static binary has no name service of its own.
fn logins() -> Outcome<BTreeSet<String>> {
    let done =
        run(&["getent", "passwd"], None, None).map_err(|error| format!("getent: {error}"))?;
    if done.code != 0 || done.stdout.is_empty() {
        return Err("the logins of this machine cannot be listed: nothing changes".into());
    }
    let text = String::from_utf8_lossy(&done.stdout);
    Ok(text
        .lines()
        .filter_map(|line| Some(line.split_once(':')?.0.to_owned()))
        .collect())
}

/// The names whose records this program wrote.
fn load_state(state: &Path) -> BTreeSet<String> {
    let text = fs::read_to_string(state).unwrap_or_default();
    match Json::parse(&text)
        .ok()
        .as_ref()
        .and_then(|state| state.get("managed"))
    {
        Some(Json::List(names)) => {
            let names = names.iter().filter_map(Json::as_str);
            names
                .filter(|name| is_name(name))
                .map(str::to_owned)
                .collect()
        }
        _ => BTreeSet::new(),
    }
}

fn replace(path: &Path, text: &str, mode: Option<u32>) -> Outcome<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, text)?;
    if let Some(mode) = mode {
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    }
    Ok(fs::rename(&tmp, path)?)
}

fn verify_launch(args: &[String]) -> i32 {
    quiet_pipe();
    let (app, timeout) = match verify_arguments(args) {
        Ok(Some(given)) => given,
        Ok(None) => {
            println!("{VERIFY_USAGE}\n\napp: app/window name that was supposedly launched");
            return 0;
        }
        Err(error) => {
            eprintln!("{VERIFY_USAGE}\nmios-verify-launch: error: {error}");
            return 2;
        }
    };
    let app = app.trim();
    let failure = |error: String| {
        vec![
            ("success".to_owned(), Json::Bool(false)),
            ("app".to_owned(), Json::Str(app.to_owned())),
            ("launched".to_owned(), Json::Bool(false)),
            ("error".to_owned(), Json::Str(error)),
        ]
    };
    if app.is_empty() {
        let mut fields = failure("pass an app/window name".into());
        fields.remove(1);
        println!("{}", Json::Dict(fields).dumps(false, true));
        return 64;
    }
    // No answer is never taken for a launch.
    let answer = match ask_daemon(app, timeout) {
        Ok(Json::Dict(mut fields)) => {
            if !fields.iter().any(|field| field.0 == "app") {
                fields.push(("app".into(), Json::Str(app.into())));
            }
            match fields.iter_mut().find(|field| field.0 == "success") {
                Some(field) => field.1 = Json::Bool(true),
                None => fields.push(("success".into(), Json::Bool(true))),
            }
            Json::Dict(fields)
        }
        Ok(_) => Json::Dict(failure("daemon returned non-object".into())),
        Err(error) => {
            let mut fields = failure(format!("daemon-agent verify unavailable: {error}"));
            fields.push(("checked_by".into(), Json::Str("mios-verify-launch".into())));
            Json::Dict(fields)
        }
    };
    println!("{}", answer.dumps(false, false));
    i32::from(answer.get("launched") != Some(&Json::Bool(true)))
}

/// (app, timeout in seconds), or None when help was asked for.
fn verify_arguments(args: &[String]) -> Result<Option<(String, f64)>, String> {
    let (mut app, mut timeout, mut options) = (None, 10.0, true);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) if name == "--timeout" => (name, Some(value)),
            _ => (arg.as_str(), None),
        };
        match name {
            "--" if options => options = false,
            "-h" | "--help" if options => return Ok(None),
            "--json" if options => {} // the only output there is
            "--timeout" if options => {
                let value = given.or_else(|| args.next().map(String::as_str));
                let value = value.ok_or("argument --timeout: expected one argument")?;
                timeout = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("argument --timeout: invalid float value: '{value}'"))?;
            }
            // As argparse reads it: a lone dash and a name with a space are no options.
            _ if app.is_some()
                || options && arg.starts_with('-') && arg.len() > 1 && !arg.contains(' ') =>
            {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            _ => app = Some(arg.clone()),
        }
    }
    let app = app.ok_or("the following arguments are required: app")?;
    Ok(Some((app, timeout)))
}

fn ask_daemon(app: &str, timeout: f64) -> Outcome<Json> {
    let base = std::env::var("MIOS_DAEMON_AGENT_URL").unwrap_or_else(|_| {
        let port = std::env::var("MIOS_PORTS_DAEMON_AGENT").unwrap_or_else(|_| "8740".into());
        format!("http://127.0.0.1:{port}")
    });
    let quoted: String = app
        .bytes()
        .map(|b| match b {
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'.' | b'-' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    let url = format!("{}/verify_launch?app={quoted}", base.trim_end_matches('/'));
    let timeout = Duration::try_from_secs_f64(timeout)?;
    let reply = http(
        "GET",
        &url,
        &[("Accept", "application/json")],
        None,
        timeout,
    )?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP Error {}", reply.status).into());
    }
    Json::parse(&String::from_utf8_lossy(&reply.body))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The configuration of every tool here; the owner is kabu.
    const TOML: &str = r#"
[identity]
username = "kabu"
[accounts]
apply = ["userdb"]
groups = ["video"]
[accounts.people]
uids = [2000, 29999]
targets = ["linux", "windows"]
admin_groups = []
admin_services = []
reserved_prefixes = ["mios-cli-"]
[security.preset_hold]
units = ["held.service"]
"#;
    /// Only anna and eve become logins; the rest each fail one rule.
    const ROWS: &str = r#"[
{"name":"kabu","kind":"user","uid":2010,"os_targets":"linux","enabled":true},
{"name":"first","kind":"user","uid":1000,"os_targets":"linux","enabled":true},
{"name":"anna","kind":"user","uid":2001,"display":"Ann\u00e4","groups":["wheel","video"],"os_targets":["linux"],"enabled":true},
{"name":"bob","kind":"user","uid":2002,"os_targets":"windows","enabled":true},
{"name":"cy","kind":"user","uid":2003,"os_targets":"linux","enabled":false},
{"name":"mios-cli-1","kind":"user","uid":2004,"os_targets":"linux","enabled":true},
{"name":"svc","kind":"service","uid":2005,"os_targets":"linux","enabled":true},
{"name":"etcuser","kind":"user","uid":2006,"os_targets":"linux","enabled":true},
{"name":"../x","kind":"user","uid":2007,"os_targets":"linux","enabled":true},
{"name":"mios-sudo","kind":"user","uid":2008,"os_targets":"linux","enabled":true},
{"name":"eve","kind":"user","uid":2009,"display":"","groups":"video","os_targets":"{\"Linux\",windows}","enabled":true}
]"#;
    /// Keeps enablement in $HOST/on; preset enables a unit unless $HOST/owner names it.
    const SYSTEMCTL: &str = r#"#!/bin/sh
[ -s "$HOST/broken" ] && { echo no bus >&2; exit 1; }
echo "$*" >> "$HOST/calls"
case "$*" in *--global*) exit 0;; esac
for unit; do :; done
case "$*" in
*list-unit-files*)
  for f in "$HOST"/root/usr/lib/systemd/system/*; do u=${f##*/}
    if grep -qx "$u" "$HOST/on"; then echo "$u enabled enabled"; else echo "$u disabled enabled"; fi
  done;;
*"$(cat "$HOST/refuse")") echo "refused $unit" >&2; exit 1;;
*preset*) grep -qx "$unit" "$HOST/owner" || echo "$unit" >> "$HOST/on";;
esac
"#;
    /// The name service lists the records of a former pass as well.
    const GETENT: &str = r#"#!/bin/sh
[ -s "$HOST/broken" ] && exit 1
echo root:x:0:0::/:; echo etcuser:x:2006:2006::/:
cd "$HOST/userdb" 2>/dev/null && for f in *; do echo "${f%.user}:x:1:1::/:"; done
exit 0
"#;
    const ROSTER: &str =
        "# roster\ndisable dropped.service\nenable a.service\nenable held.service\n\
        enable off.service\nenable t@.service\nenable absent.service\nenable dropped.service\n";

    /// A machine in a temporary directory: stub commands first on PATH, its own mios.toml.
    struct Host(tempfile::TempDir);

    impl Host {
        fn new() -> Self {
            let host = Host(tempfile::tempdir().unwrap());
            let system = "root/usr/lib/systemd/system";
            for (name, text) in [
                ("mios.toml", TOML),
                ("rows", ROWS),
                ("url", ""),
                ("on", ""),
                ("owner", "off.service\n"),
                ("refuse", "nothing"),
                ("bin/systemctl", SYSTEMCTL),
                ("bin/getent", GETENT),
                ("bin/query", "#!/bin/sh\ncat \"$HOST/rows\"\n"),
                (&format!("{system}-preset/90-mios.preset"), ROSTER),
                (
                    &format!("{system}-preset/10-other.preset"),
                    "enable stranger.service\n",
                ),
                (&format!("{system}/dropped.service"), ""),
            ] {
                host.write(name, text);
            }
            for unit in ["a", "held", "off", "t@", "stranger"] {
                let text = "[Service]\n[Install]\n# x=y\nWantedBy=one.target\n\n[X]\na=b\n";
                host.write(&format!("{system}/{unit}.service"), text);
            }
            host
        }
        fn path(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }
        fn write(&self, name: &str, text: &str) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let _ = fs::remove_file(&path); // a link is replaced, not followed
            fs::write(&path, text).unwrap();
            // The stub commands are written here too.
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.path(name)).unwrap()
        }
        /// (exit status, stdout, stderr) of a `|`-separated command line; HOST is the machine's directory.
        fn run(&self, line: &str) -> (i32, String, String) {
            let home = self.0.path().to_str().unwrap();
            let path = std::env::var("PATH").unwrap();
            let done = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "port::mios_unit_presets::tests::presets_people_and_launches",
                    "--nocapture",
                ])
                .env("PRESETS_TEST_ARGS", line.replace("HOST", home))
                .env("PATH", format!("{home}/bin:{path}"))
                .env("HOST", home)
                .env("MIOS_VENDOR_TOML", self.path("mios.toml"))
                .env("MIOS_VENDOR_TOML_D", self.path("none"))
                .env("MIOS_HOST_TOML", self.path("etc/mios.toml"))
                .env("MIOS_HOST_TOML_D", self.path("etc/mios.d"))
                .env("MIOS_PG_QUERY_BIN", self.path("bin/query"))
                .env("MIOS_USERDB_DIR", self.path("userdb"))
                .env("MIOS_USERDB_STATE", self.path("state/userdb.json"))
                .env("MIOS_DAEMON_AGENT_URL", self.read("url"))
                .env("no_proxy", "*")
                .output()
                .unwrap();
            let text = |bytes| String::from_utf8(bytes).unwrap().replace(home, "HOST");
            let stdout = text(done.stdout);
            let stdout = stdout.split_once("<<<\n").unwrap().1;
            let stdout = stdout.split(">>>").next().unwrap().to_owned();
            (done.status.code().unwrap(), stdout, text(done.stderr))
        }
        #[track_caller]
        fn step(&self, line: &str, expected: (i32, &str, &str)) {
            let (code, stdout, stderr) = self.run(line);
            assert_eq!((code, &*stdout, &*stderr), expected, "{line}");
        }
    }

    #[test]
    fn presets_people_and_launches() {
        // Host::run starts this test again as the program, so each run has its own environment.
        if let Ok(line) = std::env::var("PRESETS_TEST_ARGS") {
            let args: Vec<String> = line.split('|').map(String::from).collect();
            let tool = TOOLS.iter().find(|tool| tool.0 == args[0]).unwrap();
            println!("<<<");
            let code = tool.1(&args[1..]);
            println!(">>>");
            std::process::exit(code);
        }
        let host = Host::new();

        // Units: what stops a pass first, then a unit is preset once and follows its target.
        let presets = "mios-unit-presets|--root|HOST/root";
        let unread = "[mios-unit-presets] [security.preset_hold] cannot be read -- nothing enabled: HOST/etc/mios.toml:";
        let broken = format!("{unread} does not parse as TOML\n"); // the line itself is never quoted
        host.write("etc/mios.toml", "password = \"hunter2\n");
        host.step(presets, (3, "", &broken));
        fs::remove_file(host.path("etc/mios.toml")).unwrap();
        std::os::unix::fs::symlink("gone", host.path("etc/mios.toml")).unwrap();
        let dangling = format!("{unread} not a regular file\n");
        host.step(presets, (3, "", &dangling));
        assert!(!host.path("calls").exists());
        host.write("etc/mios.toml", "");

        let left = "[mios-unit-presets] left off ([security.preset_hold]); turn one on with systemctl enable --now: \
                    held.service\n[mios-unit-presets] kept off by another preset on this host: off.service\n";
        let refused = "[mios-unit-presets] not enabled: a.service: refused a.service\n";
        let record = "root/var/lib/mios/presets/a.service";
        host.write("refuse", "a.service");
        host.step(presets, (1, left, refused));
        assert!(!host.path(record).exists());
        let no_bus = "[mios-unit-presets] not enabled: list-unit-files failed for system: no bus\n\
             [mios-unit-presets] not enabled: list-unit-files failed for user: no bus\n\
             [mios-unit-presets] no MiOS preset roster unit is installed under HOST/root\n";
        host.write("broken", "yes");
        host.step(presets, (1, "", no_bus));
        host.write("broken", "");
        host.write("refuse", "nothing");

        let enabled =
            format!("[mios-unit-presets] enabled, starting at the next boot: a.service\n{left}");
        host.step(presets, (0, &enabled, ""));
        assert_eq!(host.read(record), "WantedBy=one.target\n");
        assert!(!host.path("root/var/lib/mios/presets/off.service").exists());
        // Moved to another target while enabled: preset again. Switched off by the owner: left alone.
        let unit = "root/usr/lib/systemd/system/a.service";
        host.write(unit, &host.read(unit).replace("one", "two"));
        host.step(presets, (0, left, ""));
        assert_eq!(host.read(record), "WantedBy=two.target\n");
        host.write("on", "");
        host.write("calls", "");
        host.step(presets, (0, left, ""));
        assert!(!host.read("calls").contains("-- a.service"));

        // Recorded only when systemctl lists the unit as enabled after its preset.
        for (after, why) in [
            (
                "echo a.service masked enabled",
                "a.service: enablement was not confirmed after preset (masked)",
            ),
            (
                ":",
                "a.service: enablement was not confirmed after preset (missing)",
            ),
            (
                "echo no bus >&2; exit 1",
                "list-unit-files failed for system: no bus",
            ),
        ] {
            let host = Host::new();
            let systemctl = format!(
                "#!/bin/sh\ncase \"$*\" in\n*--global*) ;;\n*preset-mode*) : > \"$HOST/preset\";;\n\
                 *) if [ -e \"$HOST/preset\" ]; then {after}; else echo a.service disabled enabled; fi;;\nesac\n"
            );
            host.write("bin/systemctl", &systemctl);
            let failed = format!("[mios-unit-presets] not enabled: {why}\n");
            assert_eq!(host.run(presets), (1, String::new(), failed), "{after}");
            assert!(host.path("preset").exists(), "{after}");
            assert!(!host.path(record).exists(), "{after}");
        }

        // People: reported, written once, and only the records of a former pass are removed.
        let render = "mios-userdb-render";
        let writes = "write HOST/userdb/anna.user\nwrite HOST/userdb/eve.user\n";
        let would = writes.replace("write", "would write");
        host.step("mios-userdb-render|--check", (0, &would, ""));
        host.write("mios.toml", &TOML.replace("[\"userdb\"]", "[]"));
        let only = format!("{would}[accounts].apply does not name \"userdb\": only reporting\n");
        host.step(render, (0, &only, ""));
        assert!(!host.path("userdb").exists() && !host.path("state").exists());

        host.write("mios.toml", TOML);
        host.step(render, (0, writes, ""));
        let anna = "{\n  \"disposition\": \"regular\",\n  \"gid\": 2001,\n  \"homeDirectory\": \"/var/home/anna\",\n  \
                    \"locked\": true,\n  \"memberOf\": [\n    \"video\"\n  ],\n  \"realName\": \"Ann\\u00e4\",\n  \
                    \"shell\": \"/bin/bash\",\n  \"uid\": 2001,\n  \"userName\": \"anna\"\n}\n";
        assert_eq!(host.read("userdb/anna.user"), anna);
        let eve = host.read("userdb/eve.user");
        assert!(eve.contains("\"realName\": \"eve\""), "{eve}");
        let mode = |name: &str| fs::metadata(host.path(name)).unwrap().permissions().mode();
        assert_eq!(mode("userdb/anna.user") & 0o777, 0o644);
        assert_eq!(mode("userdb") & 0o022, 0);
        let state = "state/userdb.json";
        assert_eq!(host.read(state), "{\"managed\": [\"anna\", \"eve\"]}");
        host.step(render, (0, "Nothing to change\n", ""));

        host.write("userdb/hand.user", "{}");
        host.write("rows", &ROWS.replace("anna", "hand"));
        host.step(render, (0, "remove HOST/userdb/anna.user\n", ""));
        assert!(!host.path("userdb/anna.user").exists());
        assert_eq!(host.read("userdb/hand.user"), "{}");
        assert_eq!(host.read(state), "{\"managed\": [\"eve\"]}");

        // No answer leaves the records alone.
        host.write(state, "{\"managed\": [\"anna\"]}");
        host.write("userdb/anna.user", "{}");
        host.write("rows", "[]"); // the owner is not there yet
        assert_eq!(host.run(render).0, 4);
        host.write("rows", ROWS);
        host.write("broken", "yes");
        let unlisted =
            "mios-userdb-render: the logins of this machine cannot be listed: nothing changes\n";
        host.step(render, (1, "", unlisted));
        for toml in ["[accounts]\napply = [\"userdb\"]\n", "x"] {
            host.write("mios.toml", toml);
            assert_eq!(host.run(render).0, 6, "{toml}");
        }
        assert_eq!(host.run("mios-userdb-render|--what").0, 2);
        assert_eq!(host.read("userdb/anna.user"), "{}");

        // The shipped settings only report, and give no group once the records are switched on.
        let vendor =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        let shipped = Host::new();
        shipped.write("mios.toml", &fs::read_to_string(vendor).unwrap());
        let (code, stdout, _) = shipped.run(render);
        assert_eq!(code, 0, "{stdout}");
        let line = "would write HOST/userdb/anna.user\n";
        assert!(stdout.contains(line), "{stdout}");
        assert!(!shipped.path("userdb").exists() && !shipped.path("state").exists());
        // The owner of ROWS is not the shipped one.
        let own = "[identity]\nusername = \"kabu\"\n[accounts]\napply = [\"userdb\"]\n";
        shipped.write("etc/mios.toml", own);
        assert_eq!(shipped.run(render).0, 0);
        let anna = Json::parse(&shipped.read("userdb/anna.user")).unwrap();
        assert_eq!(anna.get("uid"), Some(&Json::Int(2001)));
        assert!(anna.get("memberOf").is_none() && anna.get("privileged").is_none());
        let written: Vec<_> = files(&shipped.path("userdb")).into_keys().collect();
        assert_eq!(written, ["anna.user", "eve.user"]);

        // Launches: only what the daemon says.
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        host.write("url", &format!("http://{}/", server.server_addr()));
        let worker = std::thread::spawn(move || {
            let answers = [
                (
                    200,
                    "{\"launched\": true, \"success\": 0, \"verdict\": \"\u{e9}\"}",
                ),
                (200, "{\"launched\": false, \"app\": \"b\"}"),
                (200, "[]"),
                (404, "{\"launched\": true}"),
            ];
            answers.map(|(status, body)| {
                let request = server.recv().unwrap();
                let url = request.url().to_owned();
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
                url
            })
        });
        // One row per answer above, then a name that never reaches the daemon.
        let failed =
            "{\"success\": false, \"app\": \"x\", \"launched\": false, \"error\": \"daemon";
        let source = "\"checked_by\": \"mios-verify-launch\"}\n";
        let seen = "{\"launched\": true, \"success\": true, \"verdict\": \"\u{e9}\", \"app\": \"a b/\u{e9}\"}\n";
        let other = "{\"launched\": false, \"app\": \"b\", \"success\": true}\n";
        let odd = format!("{failed} returned non-object\"}}\n");
        let missing = format!("{failed}-agent verify unavailable: HTTP Error 404\", {source}");
        let nothing =
            "{\"success\": false, \"launched\": false, \"error\": \"pass an app/window name\"}\n";
        host.step("mios-verify-launch| a b/\u{e9} ", (0, seen, ""));
        host.step("mios-verify-launch|x", (1, other, ""));
        host.step("mios-verify-launch|x", (1, &odd, ""));
        host.step("mios-verify-launch|x", (1, &missing, ""));
        host.step("mios-verify-launch| ", (64, nothing, ""));
        let urls = worker.join().unwrap();
        assert_eq!(urls[0], "/verify_launch?app=a%20b%2F%C3%A9");
        // Nobody listens any more.
        for (args, code, end) in [
            ("|x", 1, source),
            ("|-x y", 1, source),
            ("|x|--timeout=-1", 1, source),
            ("", 2, ""),
            ("|-x", 2, ""),
            ("|x|--timeout|soon", 2, ""),
        ] {
            let (status, stdout, _) = host.run(&format!("mios-verify-launch{args}"));
            assert_eq!(status, code, "{args}");
            assert!(stdout.ends_with(end), "{args}: {stdout}");
        }
    }
}
