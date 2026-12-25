// AI-hint: Edits the cron-director's rules, asks the vision model whether a screenshot meets a condition, and sets the X11 root cursor from the SSOT theme.
// AI-related: usr/libexec/mios/mios-cron-schedule, usr/libexec/mios/mios-cu-verify, usr/libexec/mios/mios-cursor-apply
use crate::support::{at, config, http, run, Json, Outcome};
use base64::Engine;
use std::{
    env, fs,
    fs::File,
    io::{ErrorKind, Read, Write},
    net::TcpStream,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-cron-schedule", schedule),
    ("mios-cu-verify", verify),
    ("mios-cursor-apply", cursor),
];

const PROMPT_DIR: &str = "/var/lib/mios/cron-director/prompts";
const USER_RULES: &str = "/var/lib/mios/cron-director/user-rules.toml";
const RULES_HEADER: &str = "# /etc/mios/cron-rules.toml -- managed by mios-cron-schedule + read by
# mios-cron-director. Schema per [[rule]]: name / cron (5-field) / do /
# gate? (micro-LLM YES/NO). Hand-edits are preserved on add (append).\n\n";

fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn usage_error(usage: &str, problem: &str) -> i32 {
    let program = usage.split(" [").next().unwrap_or(usage);
    eprintln!("usage: {usage}\n{program}: error: {problem}");
    2
}

#[derive(Default)]
struct Args {
    options: Vec<(&'static str, String)>,
    words: Vec<String>,
}

impl Args {
    fn get(&self, name: &str) -> Option<&str> {
        let found = self.options.iter().rev().find(|row| row.0 == name);
        found.map(|row| row.1.as_str())
    }
}

/// The argparse rules callers rely on: unique prefixes, `--x=v`, and free text such as "- a list" as a value.
/// `options` pairs each name with whether it takes a value. Err is the exit status.
fn parse(
    usage: &str,
    options: &[(&'static str, bool)],
    words: usize,
    args: &[String],
) -> Result<Args, i32> {
    let option = |arg: &str| {
        let key = arg.split('=').next().unwrap_or(arg);
        let known = options.iter().chain(&[("--help", false)]);
        let named = known
            .copied()
            .find(|o| key.len() > 2 && o.0.starts_with(key));
        named.or((arg == "-h").then_some(("--help", false)))
    };
    let plain = |arg: &str| {
        !arg.starts_with('-')
            || arg.len() == 1
            || arg.parse::<f64>().is_ok()
            || (arg.contains(' ') && option(arg).is_none())
    };
    let mut parsed = Args::default();
    let mut unknown = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            parsed.words.extend(rest.by_ref().cloned());
        } else if plain(arg) {
            parsed.words.push(arg.clone());
        } else if let Some((name, takes)) = option(arg) {
            let inline = arg.split_once('=').map(|pair| pair.1.to_owned());
            let value = match (takes, inline) {
                (false, Some(text)) => {
                    let problem = format!("argument {name}: ignored explicit argument '{text}'");
                    return Err(usage_error(usage, &problem));
                }
                (false, None) if name == "--help" => {
                    say(&format!("usage: {usage}"));
                    return Err(0);
                }
                (false, None) => String::new(),
                (true, inline) => inline
                    .or_else(|| rest.next().filter(|next| plain(next)).cloned())
                    .ok_or_else(|| {
                        usage_error(usage, &format!("argument {name}: expected one argument"))
                    })?,
            };
            parsed.options.push((name, value));
        } else {
            unknown.push(arg.clone());
        }
    }
    unknown.extend(parsed.words.drain(words.min(parsed.words.len())..));
    if unknown.is_empty() {
        return Ok(parsed);
    }
    let problem = format!("unrecognized arguments: {}", unknown.join(" "));
    Err(usage_error(usage, &problem))
}

fn schedule(args: &[String]) -> i32 {
    const USAGE: &str = "mios-cron-schedule [-h] {add,list,remove} ...";
    const ADD: &str = "mios-cron-schedule add [-h] [--prompt PROMPT] [--every EVERY] [--name NAME]";
    const REMOVE: &str = "mios-cron-schedule remove [-h] --name NAME";
    let rules = env::var_os("MIOS_CRON_USER_RULES").map_or(USER_RULES.into(), PathBuf::from);
    let prompts = Path::new(PROMPT_DIR);
    let Some((command, rest)) = args.split_first() else {
        return usage_error(USAGE, "the following arguments are required: cmd");
    };
    let done = match command.as_str() {
        "add" => {
            let options = [("--prompt", true), ("--every", true), ("--name", true)];
            let given = match parse(ADD, &options, 0, rest) {
                Ok(given) => given,
                Err(code) => return code,
            };
            let prompt = given.get("--prompt").unwrap_or("").trim();
            if prompt.is_empty() {
                eprintln!("schedule: --prompt is required");
                return 2;
            }
            add(
                &rules,
                prompts,
                prompt,
                given.get("--every"),
                given.get("--name"),
            )
            .inspect(|_| reload_daemon())
        }
        "list" => {
            if let Err(code) = parse("mios-cron-schedule list [-h]", &[], 0, rest) {
                return code;
            }
            list(&rules)
        }
        "remove" => match parse(REMOVE, &[("--name", true)], 0, rest) {
            Err(code) => return code,
            Ok(given) => match given.get("--name") {
                Some(name) => remove(&rules, prompts, name).inspect(|_| reload_daemon()),
                None => return usage_error(REMOVE, "the following arguments are required: --name"),
            },
        },
        other => {
            return match parse(USAGE, &[], 1, args) {
                Err(code) => code,
                Ok(_) => usage_error(USAGE, &format!("argument cmd: invalid choice: '{other}'")),
            }
        }
    };
    match done {
        Ok(text) => {
            say(&text);
            0
        }
        Err(error) => {
            eprintln!("mios-cron-schedule: {error}");
            1
        }
    }
}

fn interval_to_cron(every: &str) -> String {
    let e = every.trim().to_lowercase();
    let field = |p: &str| p.chars().all(|c| c.is_ascii_digit() || "*/,-".contains(c));
    if e.split_whitespace().count() == 5 && e.split_whitespace().all(field) {
        return every.trim().into();
    }
    let digits = |c: char| c.is_ascii_digit();
    let first = e
        .split(|c| !digits(c))
        .find(|run| !run.is_empty())
        .unwrap_or("");
    let n: u64 = first.parse().unwrap_or(0);
    // "5h", "30 m": the whole text is a number and the unit letter.
    let short = |unit: char| {
        e.strip_suffix(unit)
            .map(str::trim_end)
            .is_some_and(|number| !number.is_empty() && number.chars().all(digits))
    };
    if e.contains("week") {
        "0 9 * * 1".into()
    } else if e.contains("day") || e.contains("daily") {
        "0 9 * * *".into()
    } else if e.contains("hour") || e.contains("hr") || short('h') {
        match n {
            2..=23 => format!("0 */{n} * * *"),
            _ => "0 * * * *".into(),
        }
    } else if e.contains("min") || short('m') {
        match n {
            1..=59 => format!("*/{n} * * * *"),
            _ => "*/30 * * * *".into(),
        }
    } else {
        "0 9 * * *".into()
    }
}

/// The first eight hex digits of MD5: rules already on disk carry names made from it.
fn md5_head(data: &[u8]) -> String {
    let digest = md5(data);
    digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// MD5, for names and places the Python derived from it; it protects nothing.
pub fn md5(data: &[u8]) -> [u8; 16] {
    const TURNS: [[u32; 4]; 4] = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    let mut text = data.to_vec();
    text.push(0x80);
    text.resize(text.len().next_multiple_of(64), 0);
    if text.len() - data.len() < 9 {
        text.resize(text.len() + 64, 0);
    }
    let end = text.len() - 8;
    text[end..].copy_from_slice(&(data.len() as u64 * 8).to_le_bytes());
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for block in text.chunks(64) {
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (mix, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let word = u32_at(block, 4 * g).unwrap_or(0);
            let constant = (((i + 1) as f64).sin().abs() * 4294967296.0) as u32;
            let sum = a
                .wrapping_add(mix)
                .wrapping_add(constant)
                .wrapping_add(word);
            let next = b.wrapping_add(sum.rotate_left(TURNS[i / 16][i % 4]));
            (a, b, c, d) = (d, next, b, c);
        }
        for (total, part) in state.iter_mut().zip([a, b, c, d]) {
            *total = total.wrapping_add(part);
        }
    }
    let mut digest = [0; 16];
    for (part, word) in digest.chunks_mut(4).zip(state) {
        part.copy_from_slice(&word.to_le_bytes());
    }
    digest
}

/// Python's str() of a TOML value; None is `missing`.
fn text_of(value: Option<&toml::Value>, missing: &str) -> String {
    match value {
        None => missing.into(),
        Some(toml::Value::String(text)) => text.clone(),
        Some(toml::Value::Boolean(yes)) => if *yes { "True" } else { "False" }.into(),
        Some(other) => other.to_string(),
    }
}

fn load_rules(path: &Path) -> Outcome<Vec<toml::Table>> {
    let text = match fs::read_to_string(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        read => read.map_err(named(path))?,
    };
    let mut layer: toml::Table = text.parse()?;
    match layer.remove("rule") {
        None => Ok(Vec::new()),
        Some(rules) => Ok(rules
            .try_into()
            .map_err(|_| format!("{}: rule is not an array of tables", path.display()))?),
    }
}

fn write_rules(path: &Path, rules: &[toml::Table]) -> Outcome<()> {
    let quoted = |text: String| {
        let text = text.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{}\"", text.replace('\n', " "))
    };
    let blocks: Vec<String> = rules
        .iter()
        .map(|rule| {
            let field = |key: &str| quoted(text_of(rule.get(key), ""));
            let (name, cron, action) = (field("name"), field("cron"), field("do"));
            let gate = rule.get("gate").filter(|g| g.as_bool() != Some(false));
            let gate = Some(text_of(gate, "")).filter(|g| !g.trim().is_empty());
            let gate = gate.map_or(String::new(), |g| format!("gate = {}\n", quoted(g)));
            format!("[[rule]]\nname = {name}\ncron = {cron}\ndo   = {action}\n{gate}")
        })
        .collect();
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let text = format!("{RULES_HEADER}{}", blocks.join("\n"));
    fs::write(&temporary, text).map_err(named(Path::new(&temporary)))?;
    Ok(fs::rename(&temporary, path).map_err(named(path))?)
}

/// An I/O error that says which file it is about.
fn named(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn reload_daemon() {
    let limit = Some(Duration::from_secs(10));
    let unit = "mios-cron-director.service";
    let sent = |argv: &[&str]| run(argv, None, limit).is_ok_and(|done| done.code == 0);
    if !sent(&["systemctl", "kill", "-s", "HUP", unit]) {
        sent(&["pkill", "-HUP", "-f", "mios-cron-director"]);
    }
}

fn add(
    path: &Path,
    prompts: &Path,
    prompt: &str,
    every: Option<&str>,
    name: Option<&str>,
) -> Outcome<String> {
    let cron = interval_to_cron(every.unwrap_or(""));
    let name = match name {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => format!("sched-{}", md5_head(format!("{prompt}|{cron}").as_bytes())),
    };
    fs::create_dir_all(prompts).map_err(named(prompts))?;
    let file = prompts.join(format!("{name}.txt"));
    fs::write(&file, prompt).map_err(named(&file))?;
    let mut rules = load_rules(path)?;
    rules.retain(|rule| text_of(rule.get("name"), "None") != name);
    let action = format!("mios-scheduled-research --rule {name}");
    let row = [("name", &name), ("cron", &cron), ("do", &action)];
    rules.push(
        row.into_iter()
            .map(|(key, value)| (key.to_owned(), value.clone().into()))
            .collect(),
    );
    write_rules(path, &rules)?;
    let text = |text: &str| Json::Str(text.into());
    Ok(dict([
        ("scheduled", Json::Bool(true)),
        ("name", text(&name)),
        ("cron", text(&cron)),
        ("every", every.map_or(Json::Null, text)),
        ("prompt", text(prompt)),
        ("delivery", text("discord")),
    ])
    .dumps(false, true))
}

fn list(path: &Path) -> Outcome<String> {
    let rows = load_rules(path)?
        .into_iter()
        .map(|mut rule| {
            let mut field = |key| -> Outcome<_> {
                Ok((
                    key,
                    rule.remove(key)
                        .map_or(Ok(Json::Null), toml::Value::try_into)?,
                ))
            };
            Ok(dict([field("name")?, field("cron")?, field("do")?]))
        })
        .collect::<Outcome<Vec<_>>>()?;
    let count = Json::Int(rows.len() as i64);
    Ok(dict([("count", count), ("rules", Json::List(rows))]).pretty(2, false, true))
}

fn remove(path: &Path, prompts: &Path, name: &str) -> Outcome<String> {
    let mut rules = load_rules(path)?;
    let before = rules.len();
    rules.retain(|rule| text_of(rule.get("name"), "None") != name);
    write_rules(path, &rules)?;
    let _ = fs::remove_file(prompts.join(format!("{name}.txt")));
    let removed = Json::Int((before - rules.len()) as i64);
    Ok(dict([("removed", removed), ("name", Json::Str(name.into()))]).dumps(false, true))
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(
        rows.into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

const VISION_MODEL: &str = "qwen3-vl:4b";
const VISION_ENDPOINT: &str = "http://localhost:${MIOS_PORTS_LLM_LIGHT}/v1";
const VISION_PROMPT: &str = r#"You are a UI verification model. Given a screenshot and a
natural-language condition, verify if the condition is met on the screen.
Return ONLY a single-line JSON object:

{"ok": <true or false>, "reasoning": "<one short sentence>"}

Rules:
- Return ONLY the JSON object, no markdown fences, no extra prose.
- Be honest. If you cannot see it clearly, return {"ok": false, "reasoning": "not visible"}.
"#;

/// `name` from the environment, else the SSOT's `key`; empty counts as unset.
fn setting(name: &str, ssot: &toml::Value, key: &str) -> Option<String> {
    let set = |text: &String| !text.is_empty();
    env::var(name)
        .ok()
        .filter(set)
        .or_else(|| Some(text_of(at(ssot, key), "")).filter(set))
}

fn verify(args: &[String]) -> i32 {
    const USAGE: &str = "mios-cu-verify [-h] [--json] query";
    let given = match parse(USAGE, &[("--json", false)], 1, args) {
        Ok(given) => given,
        Err(code) => return code,
    };
    let Some(query) = given.words.first() else {
        return usage_error(USAGE, "the following arguments are required: query");
    };
    let ssot = config().unwrap_or(toml::Value::Boolean(false));
    let (ok, reasoning) = judge(query, &ssot);
    let answer = [("ok", Json::Bool(ok)), ("reasoning", Json::Str(reasoning))];
    say(&dict(answer).dumps(false, true));
    i32::from(!ok)
}

/// No screenshot is taken or sent unless the SSOT turns vision on.
fn judge(query: &str, ssot: &toml::Value) -> (bool, String) {
    let enabled = at(ssot, "ai.vision_grounding_enable").and_then(toml::Value::as_bool);
    if enabled != Some(true) {
        return (false, "vision_grounding_enable is false".into());
    }
    look(query, ssot).unwrap_or_else(|error| (false, format!("verify failed: {error}")))
}

fn look(query: &str, ssot: &toml::Value) -> Outcome<(bool, String)> {
    let model = setting("MIOS_VISION_MODEL", ssot, "ai.vision_grounding_model");
    let endpoint = setting("MIOS_VISION_ENDPOINT", ssot, "ai.vision_grounding_endpoint");
    let endpoint = endpoint.as_deref().unwrap_or(VISION_ENDPOINT);
    let endpoint = mios_resolver::runtime::expand_refs(endpoint)?;
    let shot = tempfile::Builder::new().suffix(".png").tempfile()?;
    let path = shot.path().to_string_lossy();
    let taken = run(&["mios-computer-use", "screenshot", &path], None, None)
        .map_err(|error| format!("mios-computer-use: {error}"))?;
    if taken.code != 0 {
        return Err(format!("mios-computer-use screenshot exited {}", taken.code).into());
    }
    let image = base64::engine::general_purpose::STANDARD.encode(fs::read(shot.path())?);
    ask(
        endpoint.trim_end_matches('/'),
        model.as_deref().unwrap_or(VISION_MODEL),
        query,
        &image,
    )
}

fn ask(endpoint: &str, model: &str, query: &str, image: &str) -> Outcome<(bool, String)> {
    let payload = serde_json::json!({
        "model": model,
        "messages": [
            {"role": "system", "content": VISION_PROMPT},
            {"role": "user", "content": [
                {"type": "text", "text": format!("Condition to verify: {query}")},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{image}")}},
            ]},
        ],
        "max_tokens": 100,
        "temperature": 0.1,
        "stream": false,
    });
    let unreachable = |why: String| format!("vision endpoint {endpoint} unreachable: {why}");
    let reply = http(
        "POST",
        &format!("{endpoint}/chat/completions"),
        &[("Content-Type", "application/json")],
        Some(payload.to_string().as_bytes()),
        Duration::from_secs(60),
    )
    .map_err(|error| unreachable(error.to_string()))?;
    if !(200..300).contains(&reply.status) {
        return Err(unreachable(format!("HTTP Error {}", reply.status)).into());
    }
    let body: serde_json::Value = serde_json::from_slice(&reply.body)?;
    let content = body["choices"][0]["message"]["content"]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("vision model returned no content: {body}"))?;
    let object = regex::Regex::new(r"\{[^{}]*\}")?
        .find(content)
        .ok_or_else(|| format!("could not parse JSON from model reply:\n{content}"))?;
    let answer = Json::parse(object.as_str())
        .map_err(|error| format!("bad JSON in model reply: {error}\n{content}"))?;
    // Python truth: a model that answers "ok": "yes" or 1 has said yes.
    let ok = match answer.get("ok") {
        None | Some(Json::Null | Json::Bool(false) | Json::Int(0)) => false,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::Float(number)) => *number != 0.0,
        Some(Json::List(rows)) => !rows.is_empty(),
        Some(_) => true,
    };
    let reasoning = match answer.get("reasoning") {
        None => String::new(),
        Some(Json::Str(text)) => text.clone(),
        Some(other) => other.dumps(false, false),
    };
    Ok((ok, reasoning))
}

/// GTK4 leaves a toplevel's idle cursor unset, so window chrome inherits the root window's.
/// The X11 protocol is spoken directly: a static binary cannot load libXcursor.
fn cursor(_: &[String]) -> i32 {
    let display = env::var("DISPLAY").unwrap_or_default();
    if display.is_empty() {
        return 0;
    }
    let (theme, size) = match (env::var("XCURSOR_THEME"), env::var("XCURSOR_SIZE")) {
        (Ok(theme), Ok(size)) => (theme, size),
        _ => {
            let ssot = config().unwrap_or(toml::Value::Boolean(false));
            let pick = |name, key, fallback: &str| {
                env::var(name).unwrap_or_else(|_| {
                    let text = text_of(at(&ssot, key), "");
                    if text.is_empty() {
                        fallback.into()
                    } else {
                        text
                    }
                })
            };
            (
                pick(
                    "XCURSOR_THEME",
                    "theme.cursor_linux.theme",
                    "Bibata-Modern-Classic",
                ),
                pick("XCURSOR_SIZE", "theme.cursor_linux.size", "24"),
            )
        }
    };
    let done = X::open(&display)
        .map_err(|error| format!("cannot open DISPLAY '{display}': {error}"))
        .and_then(|mut x| {
            // As C's atoi reads it: "48px" is 48.
            let digits = size.trim_start().trim_start_matches('+');
            let digits = digits.split(|c: char| !c.is_ascii_digit()).next();
            let pixels = digits.and_then(|n| n.parse().ok()).filter(|n| *n > 0);
            let pixels = pixels.unwrap_or(u32::from(x.height.min(x.width)) / 48);
            let paths = cursor_paths();
            let image = theme_file(&paths, &theme, "left_ptr", 0)
                .or_else(|| theme_file(&paths, "default", "left_ptr", 0))
                .and_then(|file| cursor_image(&file, pixels));
            x.set_root_cursor(image)
                .map_err(|error| format!("theme '{theme}' could not be set: {error}"))
        });
    if let Err(error) = done {
        eprintln!("mios-cursor-apply: {error}");
        return 1;
    }
    say(&format!(
        "mios-cursor-apply: root default cursor set to {theme} (size {size}) on {display}"
    ));
    0
}

fn cursor_paths() -> Vec<PathBuf> {
    let paths = env::var("XCURSOR_PATH").unwrap_or_else(|_| {
        "~/.local/share/icons:~/.icons:/usr/share/icons:/usr/share/pixmaps".into()
    });
    let home = env::var("HOME").unwrap_or_default();
    paths
        .split(':')
        .map(|path| match path.strip_prefix('~') {
            Some(rest) => format!("{home}{rest}").into(),
            None => path.into(),
        })
        .collect()
}

/// The cursor file from `theme`, else from the themes the first index.theme found says it inherits.
fn theme_file(paths: &[PathBuf], theme: &str, name: &str, depth: usize) -> Option<Vec<u8>> {
    let dirs = || paths.iter().map(|path| path.join(theme));
    if let Some(file) = dirs().find_map(|dir| fs::read(dir.join("cursors").join(name)).ok()) {
        return Some(file);
    }
    let inherits = dirs().find_map(|dir| {
        let index = fs::read_to_string(dir.join("index.theme")).ok()?;
        let line = index.lines().find_map(|l| l.strip_prefix("Inherits"))?;
        Some(line.trim_start().strip_prefix('=')?.to_owned())
    })?;
    inherits
        .split([',', ';', ' ', '\t'])
        .filter(|parent| !parent.is_empty() && *parent != theme && depth < 8)
        .find_map(|parent| theme_file(paths, parent, name, depth + 1))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let word = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(word.try_into().ok()?))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let word = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes(word.try_into().ok()?))
}

#[derive(Debug, PartialEq)]
struct Image {
    width: u32,
    height: u32,
    hot: (u32, u32),
    argb: Vec<u8>,
}

/// The first image of the nominal size nearest `want` in an Xcursor file.
fn cursor_image(file: &[u8], want: u32) -> Option<Image> {
    const IMAGE: u32 = 0xfffd_0002;
    if !file.starts_with(b"Xcur") {
        return None;
    }
    let toc = u32_at(file, 4)? as usize;
    let count = (u32_at(file, 12)? as usize).min(file.len() / 12);
    let start = (0..count)
        .map(|row| toc + 12 * row)
        .filter(|row| u32_at(file, *row) == Some(IMAGE))
        .min_by_key(|row| u32_at(file, row + 4).map_or(u32::MAX, |size| size.abs_diff(want)))?;
    let chunk = file.get(u32_at(file, start + 8)? as usize..)?;
    let (width, height) = (u32_at(chunk, 16)?, u32_at(chunk, 20)?);
    let hot = (u32_at(chunk, 24)?, u32_at(chunk, 28)?);
    let sane = |n| (1..=0x7fff).contains(&n);
    if !sane(width) || !sane(height) || hot.0 > width || hot.1 > height {
        return None;
    }
    let argb = chunk.get(36..36 + (width * height * 4) as usize)?.to_vec();
    Some(Image {
        width,
        height,
        hot,
        argb,
    })
}

/// The MIT-MAGIC-COOKIE-1 an Xauthority file holds for this server, or an empty one.
fn cookie(file: &[u8], address: &[u8], display: &str) -> Vec<u8> {
    const WILD: [u8; 2] = [0xff, 0xff];
    fn field<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (size, tail) = rest.split_first_chunk::<2>()?;
        let (text, tail) = tail.split_at_checked(u16::from_be_bytes(*size).into())?;
        *rest = tail;
        Some(text)
    }
    let mut rest = file;
    while let Some((family, tail)) = rest.split_first_chunk::<2>() {
        rest = tail;
        let mut next = || field(&mut rest);
        let (Some(host), Some(number), Some(name), Some(data)) = (next(), next(), next(), next())
        else {
            break;
        };
        if (*family == WILD || host == address)
            && (number.is_empty() || number == display.as_bytes())
            && name == b"MIT-MAGIC-COOKIE-1"
        {
            return data.to_vec();
        }
    }
    Vec::new()
}

/// One X11 connection, little-endian; the server drops everything it made when it closes.
struct X {
    wire: File,
    root: u32,
    width: u16,
    height: u16,
    ids: u32,
}

impl X {
    fn open(display: &str) -> Outcome<X> {
        let (host, number) = display.rsplit_once(':').ok_or("no display number")?;
        let (number, screen) = number.split_once('.').unwrap_or((number, "0"));
        let index: u16 = number.parse()?;
        let mut address = fs::read_to_string("/proc/sys/kernel/hostname")
            .unwrap_or_default()
            .trim()
            .as_bytes()
            .to_vec();
        let socket = if matches!(host, "" | "unix") {
            OwnedFd::from(UnixStream::connect(format!("/tmp/.X11-unix/X{index}"))?)
        } else {
            let port = index.checked_add(6000).ok_or("bad display number")?;
            let stream = TcpStream::connect((host, port))?;
            match stream.peer_addr()?.ip() {
                ip if ip.is_loopback() => {}
                std::net::IpAddr::V4(ip) => address = ip.octets().into(),
                std::net::IpAddr::V6(ip) => address = ip.octets().into(),
            }
            OwnedFd::from(stream)
        };
        let mut wire = File::from(socket);
        let authority = env::var("XAUTHORITY")
            .unwrap_or_else(|_| format!("{}/.Xauthority", env::var("HOME").unwrap_or_default()));
        let key = cookie(&fs::read(authority).unwrap_or_default(), &address, number);
        let name: &[u8] = if key.is_empty() {
            b""
        } else {
            b"MIT-MAGIC-COOKIE-1"
        };
        // Byte order and protocol 11.0, then the lengths of the authorization name and data.
        let lengths = [name.len() as u32, key.len() as u32];
        let mut hello = words(&[u32::from(b'l') | 11 << 16, lengths[0] << 16, lengths[1]]);
        for part in [name, &key] {
            hello.extend(part);
            hello.resize(hello.len().next_multiple_of(4), 0);
        }
        wire.write_all(&hello)?;
        let mut head = [0; 8];
        wire.read_exact(&mut head)?;
        let mut setup = vec![0; usize::from(u16::from_le_bytes([head[6], head[7]])) * 4];
        wire.read_exact(&mut setup)?;
        if head[0] != 1 {
            let reason = String::from_utf8_lossy(&setup);
            return Err(reason.trim_end_matches(['\0', '\n']).to_owned().into());
        }
        let screen = screen_at(&setup, screen.parse()?).ok_or("no such screen")?;
        let (root, width, height, ids) = screen;
        Ok(X {
            wire,
            root,
            width,
            height,
            ids,
        })
    }

    fn id(&mut self) -> u32 {
        self.ids += 1;
        self.ids
    }

    fn send(&mut self, major: u8, minor: u8, fields: &[u32], data: &[u8]) -> Outcome<()> {
        let size = (1 + fields.len() + data.len().div_ceil(4)) as u32;
        let mut request = words(&[u32::from(major) | u32::from(minor) << 8 | size << 16]);
        request.extend(words(fields));
        request.extend(data);
        request.resize(size as usize * 4, 0);
        Ok(self.wire.write_all(&request)?)
    }

    /// The next reply; an error for any request sent before it ends the wait.
    fn reply(&mut self) -> Outcome<Vec<u8>> {
        loop {
            let mut packet = vec![0; 32];
            self.wire.read_exact(&mut packet)?;
            match packet[0] {
                0 => return Err(format!("X error {} (request {})", packet[1], packet[10]).into()),
                1 => {
                    let more = u32_at(&packet, 4).unwrap_or(0) as usize * 4;
                    packet.resize(32 + more, 0);
                    self.wire.read_exact(&mut packet[32..])?;
                    return Ok(packet);
                }
                _ => {}
            }
        }
    }

    /// RENDER's major opcode and its 32-bit ARGB picture format.
    fn argb_format(&mut self) -> Outcome<Option<(u8, u32)>> {
        self.send(98, 0, &[6], b"RENDER")?;
        let found = self.reply()?;
        if found[8] == 0 {
            return Ok(None);
        }
        self.send(found[9], 0, &[0, 11], b"")?;
        let version = self.reply()?;
        if (u32_at(&version, 8), u32_at(&version, 12)) < (Some(0), Some(5)) {
            return Ok(None);
        }
        self.send(found[9], 1, &[], b"")?;
        let formats = self.reply()?;
        let count = u32_at(&formats, 8).unwrap_or(0) as usize;
        let shifts = [(16, 0xff), (8, 0xff), (0, 0xff), (24, 0xff)];
        let argb = formats[32..].chunks(28).take(count).find(|row| {
            let field = |i| (u16_at(row, 8 + 4 * i), u16_at(row, 10 + 4 * i));
            row[4..6] == [1, 32]
                && (0..4).all(|i| field(i) == (Some(shifts[i].0), Some(shifts[i].1)))
        });
        Ok(argb.and_then(|row| Some((found[9], u32_at(row, 0)?))))
    }

    /// Without a theme image the core cursor font's arrow stands in, as libXcursor does.
    fn set_root_cursor(&mut self, image: Option<Image>) -> Outcome<()> {
        let render = self.argb_format()?;
        let cursor = self.id();
        if let (Some(image), Some((render, format))) = (image, render) {
            let (pixmap, gc, picture) = (self.id(), self.id(), self.id());
            let size = image.width | image.height << 16;
            self.send(53, 32, &[pixmap, self.root, size], b"")?;
            self.send(55, 0, &[gc, pixmap, 0], b"")?;
            // One request carries at most 65535 words, so the image goes over row by row.
            for (y, row) in image.argb.chunks(image.width as usize * 4).enumerate() {
                let place = [pixmap, gc, image.width | 1 << 16, (y as u32) << 16, 32 << 8];
                self.send(72, 2, &place, row)?;
            }
            self.send(render, 4, &[picture, pixmap, format, 0], b"")?;
            let hot = image.hot.0 | image.hot.1 << 16;
            self.send(render, 27, &[cursor, picture, hot], b"")?;
        } else {
            let font = self.id();
            self.send(45, 0, &[font, 6], b"cursor")?;
            let glyphs = 68 | 69 << 16;
            // Black on white: six 16-bit colour parts.
            let colours = [0, 0xffff << 16, 0xffff_ffff];
            let fields = [
                cursor, font, font, glyphs, colours[0], colours[1], colours[2],
            ];
            self.send(94, 0, &fields, b"")?;
        }
        self.send(2, 0, &[self.root, 1 << 14, cursor], b"")?;
        self.send(43, 0, &[], b"")?;
        self.reply().map(drop)
    }
}

fn words(fields: &[u32]) -> Vec<u8> {
    fields.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// Root window, width and height of one screen in the connection setup, and the base of our resource ids.
fn screen_at(setup: &[u8], wanted: u8) -> Option<(u32, u16, u16, u32)> {
    let vendor = usize::from(u16_at(setup, 16)?).next_multiple_of(4);
    let mut at = 32 + vendor + 8 * usize::from(*setup.get(21)?);
    if wanted >= *setup.get(20)? {
        return None;
    }
    for _ in 0..wanted {
        let depths = *setup.get(at + 39)?;
        at += 40;
        for _ in 0..depths {
            at += 8 + 24 * usize::from(u16_at(setup, at + 2)?);
        }
    }
    let size = (u16_at(setup, at + 20)?, u16_at(setup, at + 22)?);
    Some((u32_at(setup, at)?, size.0, size.1, u32_at(setup, 4)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_arguments_and_cookies_are_read() {
        // Names and cron lines the Python printed for the prompt "x".
        for (every, cron, name) in [
            ("5h", "0 */5 * * *", "60d9f115"),
            ("weekly", "0 9 * * 1", "edde8ac5"),
            ("0 7 * * 1-5", "0 7 * * 1-5", "a04d4c46"),
            ("90m", "*/30 * * * *", "bcf07308"),
            ("fortnight", "0 9 * * *", "3b6d807b"),
            ("*/5  * * * *", "*/5  * * * *", "3d868854"),
            ("45min", "*/45 * * * *", "d63d794e"),
            ("24 hours", "0 * * * *", "5f61b17b"),
        ] {
            assert_eq!(interval_to_cron(every), cron, "{every}");
            assert_eq!(md5_head(format!("x|{cron}").as_bytes()), name, "{every}");
        }
        // `md5sum` of 55, 56 and 64 bytes: the padding's block boundaries.
        for (size, head) in [(55, "ef1772b6"), (56, "3b0c8ac7"), (64, "014842d4")] {
            assert_eq!(md5_head(&b"a".repeat(size)), head, "{size} bytes");
        }

        let options = [("--prompt", true), ("--json", false)];
        let read = |line: &str| {
            let args: Vec<_> = line.split('|').map(str::to_owned).collect();
            parse("t [-h]", &options, 1, &args)
        };
        for (line, prompt, json, words) in [
            (
                "--prom|- check the news|--json|word",
                Some("- check the news"),
                Some(""),
                vec!["word"],
            ),
            ("--prompt=-x", Some("-x"), None, vec![]),
            ("--|-x", None, None, vec!["-x"]),
        ] {
            let given = read(line).unwrap();
            let named = (given.get("--prompt"), given.get("--json"));
            assert_eq!(named, (prompt, json), "{line}");
            assert_eq!(given.words, words, "{line}");
        }
        for wrong in ["--prompt", "--prompt|-x", "a|b", "-z"] {
            assert_eq!(read(wrong).err(), Some(2), "{wrong}");
        }

        for ssot in ["", "[ai]", "[ai]\nvision_grounding_enable = false"] {
            let off = (false, "vision_grounding_enable is false".into());
            let table = toml::Value::Table(ssot.parse().unwrap());
            assert_eq!(judge("open?", &table), off, "{ssot}");
        }

        let mut file = Vec::new();
        for (family, host, number, data) in [(256u16, "h", "1", "one"), (0xffff, "", "2", "two")] {
            file.extend(family.to_be_bytes());
            for text in [host, number, "MIT-MAGIC-COOKIE-1", data] {
                file.extend((text.len() as u16).to_be_bytes());
                file.extend(text.as_bytes());
            }
        }
        for (label, file, host, display, expected) in [
            ("same host", &file[..], "h", "1", "one"),
            ("any host", &file[..], "other", "2", "two"),
            ("wrong host", &file[..], "other", "1", ""),
            ("cut short", &file[..9], "h", "1", ""),
        ] {
            let found = cookie(file, host.as_bytes(), display);
            assert_eq!(found, expected.as_bytes(), "{label}");
        }
    }

    #[test]
    fn rules_cursors_and_vision_replies_are_handled() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let (path, prompts) = (dir.join("rules.toml"), dir.join("prompts"));
        assert_eq!(
            list(&path).unwrap(),
            "{\n  \"count\": 0,\n  \"rules\": []\n}"
        );
        fs::write(
            &path,
            "[[rule]]\nname=5\ncron=\"a\"\nx=1\ngate=\"  g\\\"\\t \"\ndo=true\n",
        )
        .unwrap();
        let prompt = "a \"q\" é\nb\\c";
        for turn in ["added", "replaced"] {
            assert_eq!(
                add(&path, &prompts, prompt, Some("every 30 Minutes"), None).unwrap(),
                r#"{"scheduled": true, "name": "sched-ab19902a", "cron": "*/30 * * * *", "every": "every 30 Minutes", "prompt": "a \"q\" \u00e9\nb\\c", "delivery": "discord"}"#,
                "{turn}"
            );
        }
        let stored = prompts.join("sched-ab19902a.txt");
        assert_eq!(fs::read_to_string(&stored).unwrap(), prompt);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!(
                "{RULES_HEADER}[[rule]]\nname = \"5\"\ncron = \"a\"\ndo   = \"True\"\ngate = \"  g\\\"\t \"\n\n\
                 [[rule]]\nname = \"sched-ab19902a\"\ncron = \"*/30 * * * *\"\n\
                 do   = \"mios-scheduled-research --rule sched-ab19902a\"\n"
            )
        );
        assert_eq!(
            remove(&path, &prompts, "sched-ab19902a").unwrap(),
            r#"{"removed": 1, "name": "sched-ab19902a"}"#
        );
        assert!(!stored.exists());
        for broken in ["bad [", "rule=\"ab\"", "rule=[1]"] {
            fs::write(&path, broken).unwrap();
            assert!(add(&path, &prompts, "x", None, None).is_err(), "{broken}");
            assert!(remove(&path, &prompts, "x").is_err(), "{broken}");
            assert_eq!(fs::read_to_string(&path).unwrap(), broken);
        }

        let mut file = b"Xcur".to_vec();
        file.extend(words(&[16, 0x10000, 2]));
        file.extend(words(&[0xfffd0002, 16, 40, 0xfffd0002, 32, 80]));
        for pixel in [7, 9] {
            file.extend(words(&[36, 0xfffd0002, 0, 1, 1, 1, 1, 0, 0, pixel]));
        }
        fs::create_dir_all(dir.join("base/cursors")).unwrap();
        fs::create_dir_all(dir.join("child")).unwrap();
        fs::write(dir.join("base/cursors/left_ptr"), &file).unwrap();
        let index = "[Icon Theme]\nInherits = child,gone;base\n";
        fs::write(dir.join("child/index.theme"), index).unwrap();
        let paths = [dir.join("none"), dir.to_path_buf()];
        let themed = |name| theme_file(&paths, "child", name, 0);
        assert_eq!(themed("left_ptr").as_ref(), Some(&file));
        assert_eq!(themed("absent"), None);
        for (want, pixel) in [(20, 7), (30, 9)] {
            let argb = cursor_image(&file, want).map(|image| image.argb);
            assert_eq!(argb, Some(words(&[pixel])), "size {want}");
        }
        assert_eq!(cursor_image(&file[..100], 32), None);

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1", server.server_addr());
        let refused = format!("vision endpoint {endpoint} unreachable: HTTP Error 500");
        let cases = [
            (
                200,
                r#"sure: {\"ok\": true, \"reasoning\": \"seen\"}"#,
                Ok((true, "seen")),
            ),
            (200, r#"{\"ok\": 0}"#, Ok((false, ""))),
            (
                200,
                "no idea",
                Err("could not parse JSON from model reply:\nno idea"),
            ),
            (500, "", Err(refused.as_str())),
        ];
        let replies = cases.map(|case| (case.0, case.1));
        let worker = std::thread::spawn(move || {
            for (status, content) in replies {
                let mut request = server.recv().unwrap();
                let mut sent = String::new();
                request.as_reader().read_to_string(&mut sent).unwrap();
                assert!(request.url() == "/v1/chat/completions" && sent.contains("base64,QUJD"));
                let body = format!(r#"{{"choices":[{{"message":{{"content":"{content}"}}}}]}}"#);
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        for (status, content, expected) in cases {
            let answer = ask(&endpoint, "m", "open?", "QUJD").map_err(|error| error.to_string());
            let expected = expected
                .map(|(ok, why)| (ok, why.to_owned()))
                .map_err(str::to_owned);
            assert_eq!(answer, expected, "{status} {content}");
        }
        worker.join().unwrap();
    }
}
