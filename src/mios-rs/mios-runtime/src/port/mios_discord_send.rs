// AI-hint: Posts one Discord channel message or DM with an honest JSON result, and refreshes the CDI specs when an eGPU or accelerator is plugged or unplugged.
// AI-related: /etc/mios/hermes/discord.env, usr/lib/udev/rules.d/99-mios-egpu.rules, usr/libexec/mios/mios-cdi-gen, usr/libexec/mios/mios-scheduled-research
use crate::support::{http, quiet_pipe, Json, Outcome};
use std::{
    ffi::CString,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-discord-send", discord_send),
    ("mios-egpu-hotplug", egpu_hotplug),
];

const API: &str = "https://discord.com/api/v10";
const MAX_CONTENT: usize = 2000; // the API's own message limit
const MEMBER_SEARCH_LIMIT: usize = 5;
const MIN_SUBSTRING: usize = 3;
const MAX_ERROR_BODY: usize = 200;

const SEND_HELP: &str = "\
usage: mios-discord-send [-h] [--channel CHANNEL] [--user USER] [--timeout TIMEOUT] content [content ...]

  content            message text
  --channel CHANNEL  channel id (else default); a non-numeric value is treated as a @user DM
  --user USER        DM a user by @name or id (resolves + opens a DM channel)
  --timeout TIMEOUT  seconds allowed for each request (default 12)";

const HOTPLUG_HELP: &str = "\
usage: mios-egpu-hotplug [-h] [--action {add,remove}] [--devpath DEVPATH] [--dry-run] [--json] [{add,remove}] [devpath]

  --action {add,remove}  hotplug action (or the first argument, as udev passes it)
  --devpath DEVPATH      sysfs device path (or the second argument)
  --dry-run              simulate without writing system state
  --json                 output the result as JSON";

#[derive(Default, Debug)]
struct Args {
    options: Vec<(&'static str, String)>,
    words: Vec<String>,
    /// An option stood between two words.
    split: bool,
}

impl Args {
    fn last(&self, name: &str) -> Option<&str> {
        let found = self.options.iter().rev().find(|row| row.0 == name);
        found.map(|row| row.1.as_str())
    }
}

/// Read `args`; `options` pairs a name with whether it takes a value. Err(None) asks for help.
/// Message text such as "- item" or "-5" is a word, not an option.
fn parse(options: &[(&'static str, bool)], args: &[String]) -> Result<Args, Option<String>> {
    let mut out = Args::default();
    let (mut closed, mut literal) = (false, false);
    let find = |arg: &str| {
        let name = arg.split('=').next();
        options.iter().find(|option| Some(option.0) == name)
    };
    let is_word = |arg: &str| {
        !arg.starts_with('-')
            || arg == "-"
            || arg.parse::<f64>().is_ok()
            || (arg.contains(' ') && find(arg).is_none())
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if !literal && arg == "--" {
            literal = true;
            continue;
        }
        if literal || is_word(arg) {
            out.split |= closed;
            out.words.push(arg.clone());
            continue;
        }
        closed = !out.words.is_empty();
        if arg == "-h" || arg == "--help" {
            return Err(None);
        }
        let &(name, valued) = find(arg).ok_or(format!("unrecognized arguments: {arg}"))?;
        let value = match (valued, arg.split_once('=')) {
            (true, Some((_, value))) => value.to_owned(),
            (true, None) => {
                let mut next = args.next();
                if next.is_some_and(|value| value == "--") {
                    literal = true;
                    next = args.next();
                }
                next.filter(|value| literal || is_word(value))
                    .ok_or(format!("argument {name}: expected one argument"))?
                    .clone()
            }
            (false, None) => String::new(),
            (false, Some(_)) => return Err(Some(format!("argument {name}: takes no value"))),
        };
        out.options.push((name, value));
    }
    Ok(out)
}

/// Print the help or the usage error and return the exit status.
fn usage(help: &str, error: Option<String>) -> i32 {
    quiet_pipe();
    let Some(error) = error else {
        println!("{help}");
        return 0;
    };
    let line = help.lines().next().unwrap_or_default();
    let program = line.split(' ').nth(1).unwrap_or_default();
    eprintln!("{line}\n{program}: error: {error}");
    2
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn failure(error: String) -> Json {
    dict([("success", Json::Bool(false)), ("error", Json::Str(error))])
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// KEY=value lines of the bot's env file, for the names the environment does not hold yet.
fn load_env(path: &str) {
    let bytes = std::fs::read(path).unwrap_or_default();
    for line in String::from_utf8_lossy(&bytes).lines().map(str::trim) {
        let Some((key, value)) = line.split_once('=').filter(|_| !line.starts_with('#')) else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let bare = ['"', '\''].iter().find_map(|q| {
            let inner = value.strip_prefix(*q)?;
            inner.strip_suffix(*q)
        });
        if !key.is_empty() && !line.contains('\0') && std::env::var_os(key).is_none() {
            std::env::set_var(key, bare.unwrap_or(value));
        }
    }
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn percent(value: &str) -> String {
    let encode = |b: u8| match b {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
            (b as char).to_string()
        }
        _ => format!("%{b:02X}"),
    };
    value.bytes().map(encode).collect()
}

fn id_of(row: &Json) -> Option<String> {
    match row.get("id")? {
        Json::Str(id) if !id.is_empty() => Some(id.clone()),
        Json::Int(id) => Some(id.to_string()),
        _ => None,
    }
}

fn rows(value: Option<&Json>) -> &[Json] {
    match value {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

/// The first DM in the gateway's channel directory whose name fits; the inner None is an entry without an id.
fn in_directory(directory: &Json, name: &str) -> Option<Option<String>> {
    let clean = |name: &str| name.trim().trim_matches(['@', '.', '_']).to_lowercase();
    let wanted = clean(name);
    let discord = directory.get("platforms").and_then(|p| p.get("discord"));
    let fits = |row: &&Json| {
        let known = clean(row.get("name").and_then(Json::as_str).unwrap_or_default());
        row.get("type").and_then(Json::as_str) == Some("dm")
            && !known.is_empty()
            && !wanted.is_empty()
            && (known == wanted
                || (wanted.chars().count() >= MIN_SUBSTRING
                    && (known.contains(&wanted) || wanted.contains(&known))))
    };
    rows(discord).iter().find(fits).map(id_of)
}

enum Failed {
    Status(u16, String),
    Other(String),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Failed::Status(code, _) => write!(f, "HTTP Error {code}"),
            Failed::Other(error) => f.write_str(error),
        }
    }
}

struct Discord<'a> {
    api: &'a str,
    token: &'a str,
    timeout: Duration,
}

impl Discord<'_> {
    fn call(&self, path: &str, post: Option<Json>) -> Result<Json, Failed> {
        let other =
            |error: Box<dyn std::error::Error + Send + Sync>| Failed::Other(error.to_string());
        let auth = format!("Bot {}", self.token);
        let reply = http(
            if post.is_some() { "POST" } else { "GET" },
            &format!("{}{path}", self.api),
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
                ("User-Agent", "mios-discord-send/2 (+local MiOS)"),
            ],
            post.map(|body| body.dumps(false, true).into_bytes())
                .as_deref(),
            self.timeout,
        )
        .map_err(other)?;
        let body = String::from_utf8_lossy(&reply.body);
        if !(200..300).contains(&reply.status) {
            let detail = body.chars().take(MAX_ERROR_BODY).collect();
            return Err(Failed::Status(reply.status, detail));
        }
        Json::parse(&body).map_err(other)
    }

    /// A user id from an id, the channel directory, or a member search in each of the bot's guilds.
    fn resolve(&self, target: &str) -> Option<String> {
        let name = target.trim_start_matches('@').trim();
        if digits(name) {
            return Some(name.to_owned());
        }
        let directory = env("MIOS_HERMES_CHANNEL_DIR").unwrap_or_else(|| {
            let home = env("HERMES_HOME").or_else(|| env("MIOS_HERMES_HOME"));
            home.unwrap_or_else(|| "/var/lib/mios/hermes".into()) + "/channel_directory.json"
        });
        let known = std::fs::read_to_string(directory)
            .ok()
            .and_then(|body| Json::parse(&body).ok());
        if let Some(found) = known.and_then(|known| in_directory(&known, name)) {
            return found;
        }
        let guilds = self.call("/users/@me/guilds", None).ok();
        let wanted = name.to_lowercase();
        rows(guilds.as_ref()).iter().find_map(|guild| {
            let search = format!(
                "/guilds/{}/members/search?query={}&limit={MEMBER_SEARCH_LIMIT}",
                percent(&id_of(guild)?),
                percent(name)
            );
            let members = self.call(&search, None).ok();
            let fits = |user: &&Json| {
                let known = user.get("username").and_then(Json::as_str);
                let known = known.unwrap_or_default().to_lowercase();
                known == wanted
                    || (name.chars().count() >= MIN_SUBSTRING && known.contains(&wanted))
            };
            let mut users = rows(members.as_ref()).iter().filter_map(|m| m.get("user"));
            users.find(fits).map(id_of)
        })?
    }

    fn open_dm(&self, target: &str) -> Result<String, String> {
        let user = self.resolve(target).ok_or_else(|| {
            format!("could not resolve discord user '{target}' (bot must share a guild and have the GUILD_MEMBERS intent)")
        })?;
        let dm = self
            .call(
                "/users/@me/channels",
                Some(dict([("recipient_id", Json::Str(user))])),
            )
            .map_err(|error| format!("open-DM failed: {error}"))?;
        id_of(&dm).ok_or_else(|| "open-DM returned no channel".into())
    }

    /// Post `content` to a user's DM or to a channel id.
    fn send(&self, user: Option<&str>, channel: &str, content: &str) -> Result<Json, Json> {
        let channel = match user {
            Some(user) => self.open_dm(user).map_err(failure)?,
            None => channel.to_owned(),
        };
        let path = format!("/channels/{}/messages", percent(&channel));
        match self.call(&path, Some(dict([("content", text(content))]))) {
            // A 200 that is not a message object, from a proxy for example, proves nothing was posted.
            Ok(sent) if !matches!(sent, Json::Dict(_)) => Err(failure(
                "send failed: the reply is not a JSON object".into(),
            )),
            Ok(sent) => {
                let mut done = vec![
                    ("success".into(), Json::Bool(true)),
                    ("channel".into(), Json::Str(channel)),
                    (
                        "message_id".into(),
                        sent.get("id").cloned().unwrap_or(Json::Null),
                    ),
                ];
                done.extend(user.map(|user| ("dm_to".into(), text(user))));
                Ok(Json::Dict(done))
            }
            Err(Failed::Status(code, detail)) => Err(dict([
                ("success", Json::Bool(false)),
                ("error", Json::Str(format!("Discord API HTTP {code}"))),
                ("detail", Json::Str(detail)),
            ])),
            Err(error) => Err(failure(format!("send failed: {error}"))),
        }
    }
}

fn discord_send(args: &[String]) -> i32 {
    let options = [("--channel", true), ("--user", true), ("--timeout", true)];
    let args = match parse(&options, args) {
        Ok(args) => args,
        Err(error) => return usage(SEND_HELP, error),
    };
    if args.words.is_empty() || args.split {
        return usage(SEND_HELP, Some("one unbroken content is required".into()));
    }
    let seconds = args.last("--timeout").unwrap_or("12").trim();
    // Zero would mean "no limit" to the transport.
    let timeout = seconds
        .parse()
        .ok()
        .filter(|s| (0.001..=86400.0).contains(s));
    let Some(timeout) = timeout.map(Duration::from_secs_f64) else {
        return usage(
            SEND_HELP,
            Some(format!("argument --timeout: invalid value: '{seconds}'")),
        );
    };
    load_env(&std::env::var("MIOS_DISCORD_ENV").unwrap_or("/etc/mios/hermes/discord.env".into()));
    let token = std::env::var("DISCORD_BOT_TOKEN").unwrap_or_default();
    // The transport is a child process; it gets the token on stdin only.
    std::env::remove_var("DISCORD_BOT_TOKEN");
    let discord = Discord {
        api: API,
        token: token.trim(),
        timeout,
    };

    let option = |name| args.last(name).unwrap_or_default().trim();
    let (user, mut channel) = (option("--user"), option("--channel").to_owned());
    let content = args.words.join(" ");
    let content: String = content.trim().chars().take(MAX_CONTENT).collect();
    let user = match (user, channel.as_str()) {
        ("", "") => None,
        ("", id) => (!digits(id)).then(|| id.to_owned()),
        (user, _) => Some(user.to_owned()),
    };
    if channel.is_empty() {
        channel = env("MIOS_DISCORD_DEFAULT_CHANNEL")
            .unwrap_or_default()
            .trim()
            .to_owned();
    }
    let (result, code) = if discord.token.is_empty() {
        (failure("no DISCORD_BOT_TOKEN configured".into()), 1)
    } else if content.is_empty() {
        (failure("empty message".into()), 64)
    } else if user.is_none() && channel.is_empty() {
        (failure("no Discord channel set -- pass --user <@name> for a DM, --channel <id>, or set mios.toml [identity].discord_channel_default".into()), 1)
    } else {
        match discord.send(user.as_deref(), &channel, &content) {
            Ok(sent) => (sent, 0),
            Err(error) => (error, 1),
        }
    };
    // Not earlier: a transport that dies at once must be an error, not a signal.
    quiet_pipe();
    println!("{}", result.dumps(false, true));
    code
}

/// Whether this user may run the file.
pub fn executable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: access() only reads the NUL-terminated path.
    path.is_file()
        && CString::new(path.as_os_str().as_bytes())
            .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
}

/// Ask an unbound new device for a driver probe, then regenerate the CDI specs.
fn hotplug(
    action: &str,
    devpath: &str,
    sys: &Path,
    cdi_gen: &Path,
    run: &[&str],
    dry_run: bool,
) -> Outcome<Json> {
    let device = sys.join(devpath.trim_start_matches('/'));
    if action == "add" && !dry_run && !device.join("driver").exists() {
        // Best effort: most devices have no such attribute.
        let probe = std::fs::OpenOptions::new()
            .write(true)
            .open(device.join("driver_probe"));
        let _ = probe.and_then(|mut file| file.write_all(b"1\n"));
    }
    let mut refreshed = false;
    let mut result = Json::Null;
    if executable(cdi_gen) {
        let mode = if dry_run { "--dry-run" } else { "--json" };
        let done = Command::new(cdi_gen).args(run).arg(mode).output()?;
        refreshed = done.status.success();
        result = if refreshed {
            let out = String::from_utf8_lossy(&done.stdout);
            Json::parse(&out).unwrap_or_else(|_| text(out.trim()))
        } else {
            let error = String::from_utf8_lossy(&done.stderr);
            Json::Str(format!("cdi_gen_error: {}", error.trim()))
        };
    }
    Ok(dict([
        ("status", text("success")),
        ("action", text(action)),
        ("devpath", text(devpath)),
        ("cdi_triggered", Json::Bool(refreshed)),
        ("cdi_result", result),
        ("dry_run", Json::Bool(dry_run)),
    ]))
}

/// The generator beside `program`, the installed one, or the copy in this binary (`miosd run`, in a checkout).
/// A bare program name never means the current directory.
fn generator(program: &str, installed: &str) -> (PathBuf, &'static [&'static str]) {
    let beside = Path::new(program).with_file_name("mios-cdi-gen");
    if program.contains('/') && beside.is_file() {
        return (beside, &[]);
    }
    match std::env::current_exe() {
        Ok(own) if !Path::new(installed).is_file() => (own, &["run", "mios-cdi-gen"]),
        _ => (installed.into(), &[]),
    }
}

fn egpu_hotplug(args: &[String]) -> i32 {
    let options = [
        ("--action", true),
        ("--devpath", true),
        ("--dry-run", false),
        ("--json", false),
    ];
    let args = match parse(&options, args) {
        Ok(args) => args,
        Err(error) => return usage(HOTPLUG_HELP, error),
    };
    let word = |index: usize| args.words.get(index).map(String::as_str);
    if let Some(extra) = word(2) {
        return usage(
            HOTPLUG_HELP,
            Some(format!("unrecognized arguments: {extra}")),
        );
    }
    let bad = |action: &&str| !["add", "remove"].contains(action);
    if let Some(action) = args.last("--action").into_iter().chain(word(0)).find(bad) {
        let error = format!("invalid action: '{action}' (choose from 'add', 'remove')");
        return usage(HOTPLUG_HELP, Some(error));
    }
    let action = args.last("--action").or(word(0)).unwrap_or("add");
    let devpath = args
        .last("--devpath")
        .filter(|path| !path.is_empty())
        .or(word(1));
    let devpath = devpath
        .filter(|path| !path.is_empty())
        .unwrap_or("/devices/pci0000:00/0000:00:01.0/0000:01:00.0");

    let program = std::env::args().next().unwrap_or_default();
    let (cdi_gen, run) = generator(&program, "/usr/libexec/mios/mios-cdi-gen");
    let result = match hotplug(
        action,
        devpath,
        Path::new("/sys"),
        &cdi_gen,
        run,
        args.last("--dry-run").is_some(),
    ) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("mios-egpu-hotplug: {}: {error}", cdi_gen.display());
            return 1;
        }
    };
    quiet_pipe();
    if args.last("--json").is_some() {
        println!("{}", result.pretty(2, false, true));
        return 0;
    }
    let refreshed = result.get("cdi_triggered") == Some(&Json::Bool(true));
    println!(
        "[mios-egpu-hotplug] Event: {} (Device: {devpath})",
        action.to_uppercase()
    );
    println!(
        "  - CDI Refreshed: {}",
        if refreshed { "True" } else { "False" }
    );
    match result.get("cdi_result") {
        None | Some(Json::Null) => {}
        Some(Json::Str(line)) if line.is_empty() => {}
        Some(Json::Str(line)) => println!("  - CDI Result: {line}"),
        Some(value) => println!("  - CDI Result: {}", value.dumps(false, false)),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    fn cells<const N: usize>(row: &str) -> [&str; N] {
        let cells: Vec<_> = row.split(" | ").collect();
        cells.try_into().unwrap()
    }

    #[test]
    fn a_message_goes_to_the_named_person_or_the_failure_is_reported() {
        let options = [("--user", true), ("--dry-run", false), ("--devpath", true)];
        for (line, want) in [
            (
                "- it em|-5|--user=x y|--dry-run",
                r#"["- it em", "-5"] Some("x y") false"#,
            ),
            ("--user|x|--|--foo", r#"["--foo"] Some("x") false"#),
            ("a|--user|x|b", r#"["a", "b"] Some("x") true"#),
            ("--help", "help"),
            ("-foo", "unrecognized arguments: -foo"),
            ("--dry|x", "unrecognized arguments: --dry"),
            ("--user", "argument --user: expected one argument"),
            ("--user|--dry-run", "argument --user: expected one argument"),
            ("--dry-run=1", "argument --dry-run: takes no value"),
        ] {
            let args: Vec<_> = line.split('|').map(String::from).collect();
            let got = match parse(&options, &args) {
                Ok(got) => format!("{:?} {:?} {}", got.words, got.last("--user"), got.split),
                Err(error) => error.unwrap_or("help".into()),
            };
            assert_eq!(got, want, "{line}");
        }

        let known = r#"{"platforms":{"discord":[{"type":"dm","id":"0","name":""},
            {"type":"channel","id":"1","name":"kabu"},{"type":"dm","id":"2","name":"@Kabu_"}]}}"#;
        let known = Json::parse(known).unwrap();
        for (name, id) in [
            ("kabu", Some("2")),
            ("kabu_long", Some("2")),
            ("ka", None),
            ("@", None),
        ] {
            let want = id.map(|id| Some(id.to_owned()));
            assert_eq!(in_directory(&known, name), want, "{name}");
        }

        // Each request that must arrive | the status | and the body of its answer
        let talk = [
            r#"GET /users/@me/guilds  | 200 | [{"id":"1"},{"id":"2"}]"#,
            "GET /guilds/1/members/search?query=kabu.t&limit=5  | 403 | {}",
            r#"GET /guilds/2/members/search?query=kabu.t&limit=5  | 200 | [{"user":{"id":"7","username":"other"}},{"user":{"id":"8","username":"Kabu.Test"}}]"#,
            r#"POST /users/@me/channels {"recipient_id": "8"} | 200 | {"id":"900"}"#,
            r#"POST /channels/900/messages {"content": "h\u00e9y"} | 200 | {"id":"901"}"#,
            r#"POST /channels/55/messages {"content": "hi"} | 403 | {"message": "Missing Access"}"#,
            r#"POST /users/@me/channels {"recipient_id": "77"} | 500 | "#,
            "GET /users/@me/guilds  | 200 | []",
            r#"POST /channels/55/messages {"content": "hi"} | 200 | null"#,
        ]
        .map(cells::<3>);
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let api = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            talk.map(|[_, status, body]| {
                let mut request = server.recv().unwrap();
                let mut sent = String::new();
                request.as_reader().read_to_string(&mut sent).unwrap();
                let mut headers = request.headers().iter();
                let auth = headers.find(|h| h.field.equiv("Authorization"));
                assert_eq!(auth.unwrap().value.as_str(), "Bot tok");
                let seen = format!("{} {} {sent}", request.method(), request.url());
                let status: u16 = status.parse().unwrap();
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
                seen
            })
        });
        let discord = Discord {
            api: &api,
            token: "tok",
            timeout: Duration::from_secs(5),
        };
        // user or #channel | message | what the program prints
        for row in [
            r#"@kabu.t | héy | {"success": true, "channel": "900", "message_id": "901", "dm_to": "@kabu.t"}"#,
            r#"#55 | hi | {"success": false, "error": "Discord API HTTP 403", "detail": "{\"message\": \"Missing Access\"}"}"#,
            r#"77 | hi | {"success": false, "error": "open-DM failed: HTTP Error 500"}"#,
            r#"nobody | hi | {"success": false, "error": "could not resolve discord user 'nobody' (bot must share a guild and have the GUILD_MEMBERS intent)"}"#,
            r#"#55 | hi | {"success": false, "error": "send failed: the reply is not a JSON object"}"#,
        ] {
            let [to, content, want] = cells(row);
            let got = match to.strip_prefix('#') {
                Some(channel) => discord.send(None, channel, content),
                None => discord.send(Some(to), "", content),
            };
            assert_eq!(got.is_ok(), want.starts_with(r#"{"success": true"#), "{to}");
            let got = got.unwrap_or_else(|error| error);
            assert_eq!(got.dumps(false, true), want, "{to}");
        }
        assert_eq!(worker.join().unwrap(), talk.map(|row| row[0]));
    }

    #[test]
    fn a_hotplug_probes_the_device_and_runs_the_generator_it_finds() {
        let root = tempfile::tempdir().unwrap();
        let probe = root.path().join("devices/gpu/driver_probe");
        fs::create_dir_all(probe.parent().unwrap()).unwrap();
        let cdi_gen = root.path().join("cdi");
        // The generator and its mode, the event, "refreshed result", what the probe got.
        for (program, mode, action, dry_run, want, probed) in [
            ("", 0, "add", true, "false null", ""),
            ("/bin/echo", 0o755, "add", false, r#"true "--json""#, "1\n"),
            (
                "/bin/false",
                0o755,
                "remove",
                false,
                r#"false "cdi_gen_error: ""#,
                "",
            ),
            ("/bin/false", 0o644, "remove", false, "false null", ""),
        ] {
            fs::write(&probe, "").unwrap();
            if !program.is_empty() {
                fs::copy(program, &cdi_gen).unwrap();
                fs::set_permissions(&cdi_gen, fs::Permissions::from_mode(mode)).unwrap();
            }
            let done =
                hotplug(action, "/devices/gpu", root.path(), &cdi_gen, &[], dry_run).unwrap();
            let field = |name| done.get(name).unwrap().dumps(false, true);
            let got = field("cdi_triggered") + " " + &field("cdi_result");
            assert_eq!(got, want, "{action} {program} {mode:o}");
            assert_eq!(fs::read_to_string(&probe).unwrap(), probed, "{action}");
        }

        let beside = root.path().join("mios-cdi-gen");
        let program = root.path().join("mios-egpu-hotplug").display().to_string();
        let program = program.as_str();
        let own = std::env::current_exe().unwrap();
        let (run, none): (&[&str], &[&str]) = (&["run", "mios-cdi-gen"], &[]);
        // Whether a generator lies beside the program, the program, the installed generator, what runs.
        for (has_beside, program, installed, want) in [
            (false, program, "/no/such/tool", (own.clone(), run)),
            (false, "mios-egpu-hotplug", "/no/such/tool", (own, run)),
            (false, program, "/bin/sh", ("/bin/sh".into(), none)),
            (true, program, "/bin/sh", (beside.clone(), none)),
        ] {
            if has_beside {
                fs::write(&beside, "").unwrap();
            }
            let label = format!("{program}, {installed}, {has_beside}");
            assert_eq!(generator(program, installed), want, "{label}");
        }
    }
}
