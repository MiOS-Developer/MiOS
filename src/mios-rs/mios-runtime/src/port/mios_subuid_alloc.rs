// AI-hint: Allocates and checks deterministic subordinate UID/GID ranges, and summarises documents into tiers on the local light lane.
// AI-related: usr/libexec/mios/mios-subuid-alloc, usr/libexec/mios/mios-summarize, automation/31-subuid-alloc.sh
use crate::support::{self, Json, Outcome};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env, fs,
    io::{self, IsTerminal, Read},
    path::Path,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-subuid-alloc", subuid_alloc),
    ("mios-summarize", summarize),
];

/// The options given, by full name; an unset option is absent and a switch holds "".
type Options = HashMap<&'static str, String>;

/// argparse's rules for long options: `--name value`, `--name=value` and unique prefixes.
fn options(
    help: &str,
    valued: &[&'static str],
    switches: &[&'static str],
    args: &[String],
) -> Result<Options, i32> {
    let usage = help.split("\n\n").next().unwrap_or(help);
    let program = usage.split(' ').nth(1).unwrap_or_default();
    let fail = |why: String| {
        eprintln!("{usage}\n{program}: error: {why}");
        Err(2)
    };
    let known = || valued.iter().chain(switches).copied().chain(["--help"]);
    let mut found = Options::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let matches: Vec<_> = match known().find(|full| *full == name) {
            Some(full) => vec![full],
            None if arg == "-h" => vec!["--help"],
            None if name.len() > 2 => known().filter(|full| full.starts_with(name)).collect(),
            None => Vec::new(),
        };
        let name = match matches[..] {
            [name] => name,
            [] => return fail(format!("unrecognized arguments: {arg}")),
            _ => {
                return fail(format!(
                    "ambiguous option: {arg} could match {}",
                    matches.join(", ")
                ))
            }
        };
        let value = if valued.contains(&name) {
            // A word that looks like an option is never taken as a value.
            let plain = |word: &&String| {
                !word.starts_with('-')
                    || *word == "-"
                    || word.parse::<f64>().is_ok()
                    || (word.contains(' ')
                        && !known().any(|full| word.starts_with(&format!("{full}="))))
            };
            match inline.or_else(|| args.next().filter(plain).map(String::as_str)) {
                Some(value) => value,
                None => return fail(format!("argument {name}: expected one argument")),
            }
        } else if let Some(value) = inline {
            return fail(format!(
                "argument {name}: ignored explicit argument '{value}'"
            ));
        } else if name == "--help" {
            println!("{help}");
            return Err(0);
        } else {
            ""
        };
        found.insert(name, value.to_owned());
    }
    Ok(found)
}

const ALLOC_HELP: &str = "\
usage: mios-subuid-alloc [-h] [--sync] [--check] [--user USER] [--uid UID]
                         [--subuid SUBUID] [--subgid SUBGID] [--dry-run]
                         [--json]

Deterministic /etc/subuid and /etc/subgid range generator

options:
  -h, --help       show this help message and exit
  --sync           Synchronize subuid/subgid for all system users
  --check          Verify existing subuid/subgid files have no collisions
  --user USER      Allocate for a specific username
  --uid UID        Specify UID for user
  --subuid SUBUID  Path to subuid file
  --subgid SUBGID  Path to subgid file
  --dry-run        Do not write files to disk
  --json           Output in JSON format";

const BASE_OFFSET: i64 = 100_000;
const BLOCK_SIZE: i64 = 65_536;
const MIN_UID: i64 = 1000;
const MAX_UID: i64 = 60_000;

/// user -> (first id, count)
type Ranges = BTreeMap<String, (i64, i64)>;

fn subuid_alloc(args: &[String]) -> i32 {
    support::quiet_pipe();
    let opts = match options(
        ALLOC_HELP,
        &["--user", "--uid", "--subuid", "--subgid"],
        &["--sync", "--check", "--dry-run", "--json"],
        args,
    ) {
        Ok(opts) => opts,
        Err(code) => return code,
    };
    let uid = match opts.get("--uid").map(|text| text.trim().parse()) {
        None | Some(Ok(0)) => MIN_UID,
        Some(Ok(uid)) => uid,
        Some(Err(_)) => {
            eprintln!(
                "mios-subuid-alloc: error: argument --uid: invalid int value: '{}'",
                opts["--uid"]
            );
            return 2;
        }
    };
    allocate(&opts, uid).unwrap_or_else(|why| {
        eprintln!("mios-subuid-alloc: {why}");
        1
    })
}

fn allocate(opts: &Options, uid: i64) -> Outcome<i32> {
    let show = |value: Json, text: String| match opts.contains_key("--json") {
        true => println!("{}", value.pretty(2, false, true)),
        false => println!("{text}"),
    };
    if let Some(user) = opts.get("--user").filter(|user| !user.is_empty()) {
        let base = range_base(uid)?;
        show(
            allocation(user, uid, base),
            format!("{user}:{base}:{BLOCK_SIZE}"),
        );
        return Ok(0);
    }
    let path = |name: &str, default: &str| opts.get(name).cloned().unwrap_or(default.into());
    let (subuid, subgid) = (
        path("--subuid", "/etc/subuid"),
        path("--subgid", "/etc/subgid"),
    );
    let (mut uids, mut gids) = (read_ranges(&subuid)?, read_ranges(&subgid)?);
    if opts.contains_key("--check") {
        let (uids_free, gids_free) = (collision_free(&uids), collision_free(&gids));
        let valid = uids_free && gids_free;
        let status = if valid { "valid" } else { "collision_detected" };
        show(
            dict([
                ("status", Json::Str(status.into())),
                ("subuid_entries", Json::Int(uids.len() as i64)),
                ("subgid_entries", Json::Int(gids.len() as i64)),
                ("subuid_collision_free", Json::Bool(uids_free)),
                ("subgid_collision_free", Json::Bool(gids_free)),
            ]),
            format!(
                "[mios-subuid-alloc] Collision Check: {}",
                if valid { "PASS" } else { "FAIL" }
            ),
        );
        return Ok(i32::from(!valid));
    }

    let rows = assign(regular_users(&accounts()))?;
    for (user, _, base) in &rows {
        uids.insert(user.clone(), (*base, BLOCK_SIZE));
        gids.insert(user.clone(), (*base, BLOCK_SIZE));
    }
    if !opts.contains_key("--dry-run") {
        // A read-only /etc is not an error: the ranges are still reported.
        let _ = write_ranges(&subuid, &uids).and_then(|()| write_ranges(&subgid, &gids));
    }
    let mut text = format!(
        "[mios-subuid-alloc] Synchronized {} user range(s) deterministically.",
        rows.len()
    );
    for (user, uid, base) in &rows {
        let last = base + BLOCK_SIZE - 1;
        text.push_str(&format!("\n  - {user} (UID {uid}): {base}..{last}"));
    }
    show(
        dict([
            ("status", Json::Str("synchronized".into())),
            ("count", Json::Int(rows.len() as i64)),
            (
                "allocations",
                Json::List(
                    rows.iter()
                        .map(|row| allocation(&row.0, row.1, row.2))
                        .collect(),
                ),
            ),
            ("subuid_path", Json::Str(subuid)),
            ("subgid_path", Json::Str(subgid)),
        ]),
        text,
    );
    Ok(0)
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn allocation(user: &str, uid: i64, base: i64) -> Json {
    dict([
        ("user", Json::Str(user.into())),
        ("uid", Json::Int(uid)),
        ("base", Json::Int(base)),
        ("count", Json::Int(BLOCK_SIZE)),
    ])
}

fn range_base(uid: i64) -> Outcome<i64> {
    if uid < MIN_UID {
        return Err(format!("UID {uid} below regular user threshold {MIN_UID}").into());
    }
    (uid - MIN_UID)
        .checked_mul(BLOCK_SIZE)
        .and_then(|offset| offset.checked_add(BASE_OFFSET))
        .ok_or_else(|| format!("UID {uid} is out of range").into())
}

fn read_ranges(path: &str) -> Outcome<Ranges> {
    if !Path::new(path).exists() {
        return Ok(Ranges::new());
    }
    let text = fs::read_to_string(path).map_err(|why| format!("{path}: {why}"))?;
    Ok(text
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut parts = line.split(':');
            let user = parts.next()?.to_owned();
            let mut number = || parts.next()?.trim().parse().ok();
            Some((user, (number()?, number()?)))
        })
        .collect())
}

fn write_ranges(path: &str, ranges: &Ranges) -> io::Result<()> {
    if let Some(parent) = Path::new(path).parent() {
        fs::create_dir_all(parent)?;
    }
    let lines = ranges
        .iter()
        .map(|(user, (base, count))| format!("{user}:{base}:{count}\n"));
    fs::write(path, lines.collect::<String>())
}

fn collision_free(ranges: &Ranges) -> bool {
    let mut sorted: Vec<_> = ranges.values().collect();
    sorted.sort();
    sorted
        .windows(2)
        .all(|pair| pair[0].0.saturating_add(pair[0].1) <= pair[1].0)
}

/// Every account in passwd(5) form. getent sees every NSS source, which a static binary cannot.
fn accounts() -> String {
    match support::run(&["getent", "passwd"], None, None) {
        Ok(done) if done.code == 0 => String::from_utf8_lossy(&done.stdout).into_owned(),
        _ => fs::read_to_string("/etc/passwd").unwrap_or_default(),
    }
}

/// The login accounts, and always `mios`, ordered by UID and then name.
fn regular_users(passwd: &str) -> Vec<(i64, String)> {
    let mut seen = HashSet::new();
    let mut users: Vec<_> = passwd
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let user = fields.next()?;
            let uid = fields.nth(1)?.parse().ok()?;
            ((MIN_UID..MAX_UID).contains(&uid) && seen.insert(user)).then(|| (uid, user.to_owned()))
        })
        .collect();
    if !seen.contains("mios") {
        users.push((MIN_UID, "mios".into()));
    }
    users.sort();
    users
}

/// (user, UID, first id); accounts that share a UID take the next free blocks.
fn assign(users: Vec<(i64, String)>) -> Outcome<Vec<(String, i64, i64)>> {
    let mut taken = HashSet::new();
    users
        .into_iter()
        .map(|(uid, user)| {
            let mut base = range_base(uid)?;
            while !taken.insert(base) {
                base += BLOCK_SIZE;
            }
            Ok((user, uid, base))
        })
        .collect()
}

const SUMMARIZE_HELP: &str = "\
usage: mios-summarize [-h] [--text TEXT] [--file FILE] [--tiers TIERS]
                      [--json] [--human]

options:
  -h, --help     show this help message and exit
  --text TEXT
  --file FILE
  --tiers TIERS  Comma list of tiers to generate: l0,l1 (l2 is the raw text,
                 always returned as l2_chars). Default l0,l1.
  --json
  --human        Human-readable output instead of JSON.";

const TIERS: [(&str, &str, &str); 2] = [
    (
        "l0",
        "L0 (abstract):\n  ",
        "Summarise the following document in ONE sentence (max ~100 tokens). \
         Capture the single most important fact/purpose for fast navigation. \
         Output ONLY the sentence, no preamble.",
    ),
    (
        "l1",
        "L1 (overview):\n",
        "Produce a structured OVERVIEW of the following document (max ~2000 \
         tokens): list its sections/topics, the key points, and how it would \
         be used. Use terse markdown bullets. No preamble.",
    ),
];
const MODEL_CHARS: usize = 12_000;

/// The light-lane endpoint, model and reply timeout.
struct Lane {
    endpoint: String,
    model: String,
    timeout: Duration,
}

fn summarize(args: &[String]) -> i32 {
    support::quiet_pipe();
    summarize_with(args).unwrap_or_else(|why| {
        eprintln!("mios-summarize: {why}");
        1
    })
}

fn summarize_with(args: &[String]) -> Outcome<i32> {
    let setting = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.into());
    let port = setting("MIOS_PORTS_LLM_LIGHT", "8500");
    let lane = Lane {
        endpoint: setting(
            "MIOS_SUMMARIZE_ENDPOINT",
            &format!("http://localhost:{port}"),
        ),
        model: setting("MIOS_SUMMARIZE_MODEL", "qwen3:1.7b"),
        timeout: setting("MIOS_SUMMARIZE_TIMEOUT", "120")
            .trim()
            .parse()
            .ok()
            .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
            .ok_or("MIOS_SUMMARIZE_TIMEOUT is not a number of seconds")?,
    };
    let l2_max: i64 = setting("MIOS_SUMMARIZE_L2_MAX_CHARS", "20000")
        .trim()
        .parse()
        .map_err(|_| "MIOS_SUMMARIZE_L2_MAX_CHARS is not a whole number")?;
    let mut opts = match options(
        SUMMARIZE_HELP,
        &["--text", "--file", "--tiers"],
        &["--json", "--human"],
        args,
    ) {
        Ok(opts) => opts,
        Err(code) => return Ok(code),
    };
    let refuse = |code: i32, why: String, more: Vec<(String, Json)>| {
        let mut rows = vec![
            ("ok".to_owned(), Json::Bool(false)),
            ("error".to_owned(), Json::Str(why)),
        ];
        rows.extend(more);
        println!("{}", Json::Dict(rows).dumps(false, true));
        Ok(code)
    };

    let mut source = "text".to_owned();
    let mut body = opts.remove("--text").unwrap_or_default();
    if let Some(path) = opts.remove("--file").filter(|path| !path.is_empty()) {
        match fs::read(&path) {
            // A file is read as Python's text mode reads it: every line ending becomes `\n`.
            Ok(bytes) => {
                body = String::from_utf8_lossy(&bytes)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
            }
            Err(why) => return refuse(1, format!("read failed: {path}: {why}"), vec![]),
        }
        source = path;
    }
    if body.is_empty() && !io::stdin().is_terminal() {
        let mut bytes = Vec::new();
        io::stdin().read_to_end(&mut bytes)?;
        body = String::from_utf8_lossy(&bytes).into_owned();
    }
    let body = body.trim();
    if body.is_empty() {
        return refuse(2, "no input (use --text/--file/stdin)".into(), vec![]);
    }

    let wanted = opts
        .get("--tiers")
        .map_or("l0,l1", String::as_str)
        .to_lowercase();
    let head: String = body.chars().take(MODEL_CHARS).collect();
    let mut made = Vec::new();
    for (tier, title, prompt) in TIERS {
        if wanted.split(',').any(|name| name.trim() == tier) {
            match lane.chat(prompt, &head) {
                Ok(text) => made.push((tier, title, text)),
                Err(why) => {
                    let more = vec![
                        ("endpoint".to_owned(), Json::Str(lane.endpoint)),
                        ("model".to_owned(), Json::Str(lane.model)),
                    ];
                    return refuse(1, why.to_string(), more);
                }
            }
        }
    }

    let chars = body.chars().count() as i64;
    let l2_chars = chars.min(l2_max);
    if opts.contains_key("--human") {
        println!("source: {source}  ({chars} chars)  model: {}", lane.model);
        for (_, title, text) in made.iter().filter(|row| !row.2.is_empty()) {
            println!("\n{title}{text}");
        }
        println!("\nL2: raw text available ({l2_chars} chars)");
        return Ok(0);
    }
    let mut out = vec![
        ("ok".to_owned(), Json::Bool(true)),
        ("source".to_owned(), Json::Str(source)),
        ("chars_in".to_owned(), Json::Int(chars)),
        ("model".to_owned(), Json::Str(lane.model)),
        ("l2_chars".to_owned(), Json::Int(l2_chars)),
    ];
    out.extend(
        made.into_iter()
            .map(|row| (row.0.to_owned(), Json::Str(row.2))),
    );
    println!("{}", Json::Dict(out).dumps(false, true));
    Ok(0)
}

impl Lane {
    /// One completion, tried three times with a growing pause.
    fn chat(&self, prompt: &str, document: &str) -> Outcome<String> {
        let base = self.endpoint.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let url = format!("{base}/v1/chat/completions");
        let body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": prompt},
                {"role": "user", "content": document},
            ],
            "stream": false,
            "chat_template_kwargs": {"enable_thinking": false},
        })
        .to_string();
        let mut pause = 1;
        loop {
            match self.ask(&url, body.as_bytes()) {
                Err(_) if pause < 3 => std::thread::sleep(Duration::from_secs(pause)),
                done => return done,
            }
            pause += 1;
        }
    }

    fn ask(&self, url: &str, body: &[u8]) -> Outcome<String> {
        let (status, reply) = self.post(url, body)?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP Error {status}").into());
        }
        let reply = serde_json::from_str(&String::from_utf8_lossy(&reply))?;
        let text = content(&reply).ok_or("the reply is not a chat completion")?;
        // Some models still think aloud first; only the text after that is the answer.
        let answer = text.split_once("</think>").map_or(text, |(_, rest)| rest);
        Ok(answer.trim().to_owned())
    }

    /// `support::http` hands plain-http requests to HTTPS_PROXY and ALL_PROXY, even for loopback, so
    /// a document would leave the host. The light lane is local: plain http always goes direct.
    fn post(&self, url: &str, body: &[u8]) -> Outcome<(u16, Vec<u8>)> {
        if url.starts_with("https://") {
            let headers = [("Content-Type", "application/json")];
            let reply = support::http("POST", url, &headers, Some(body), self.timeout)?;
            return Ok((reply.status, reply.body));
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .into();
        let mut reply = agent
            .post(url)
            .header("Content-Type", "application/json")
            .send(body)?;
        let status = reply.status().as_u16();
        Ok((status, reply.body_mut().read_to_vec()?))
    }
}

/// The first choice's text: "" where a level is missing or empty, None where one has the wrong type.
fn content(reply: &serde_json::Value) -> Option<&str> {
    let filled = |value: Option<&serde_json::Value>| {
        !value.is_none_or(|v| v.is_null() || [json!([]), json!({}), json!("")].contains(v))
    };
    let choices = reply.as_object()?.get("choices");
    if !filled(choices) {
        return Some("");
    }
    let message = choices?.as_array()?.first()?.as_object()?.get("message");
    if !filled(message) {
        return Some("");
    }
    let content = message?.as_object()?.get("content");
    if !filled(content) {
        return Some("");
    }
    content?.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn options_follow_argparse() {
        let parse = |args: &[String]| {
            options(
                ALLOC_HELP,
                &["--user", "--uid", "--subuid", "--subgid"],
                &["--check"],
                args,
            )
        };
        let found = parse(&words("--us bob --uid=7 --che")).unwrap();
        assert_eq!(
            (found["--user"].as_str(), found["--uid"].as_str()),
            ("bob", "7")
        );
        assert!(found.contains_key("--check"));
        assert_eq!(parse(&words("--uid -5")).unwrap()["--uid"], "-5");
        let dash_list = ["--user".to_owned(), "- a list".to_owned()];
        assert_eq!(parse(&dash_list).unwrap()["--user"], "- a list");
        for bad in [
            "--user",
            "--user --check",
            "--sub x",
            "--check=1",
            "x",
            "--",
        ] {
            assert_eq!(parse(&words(bad)), Err(2), "{bad}");
        }
    }

    #[test]
    fn shared_uids_take_the_next_block_and_mios_is_always_there() {
        let passwd = "root:x:0:0::/:/bin/sh\nubuntu:x:1000:1000::/h:/bin/sh\nz:x:1002:1::/:/s\n\
                      nobody:x:65534:1::/:/s\n";
        assert_eq!(
            assign(regular_users(passwd)).unwrap(),
            [
                ("mios".to_owned(), 1000, 100000),
                ("ubuntu".to_owned(), 1000, 165536),
                ("z".to_owned(), 1002, 231072),
            ]
        );
        assert_eq!(
            range_base(999).unwrap_err().to_string(),
            "UID 999 below regular user threshold 1000"
        );
        assert!(range_base(i64::MAX).is_err());
    }

    #[test]
    fn range_files_are_read_rewritten_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/subuid").display().to_string();
        assert!(read_ranges(&path).unwrap().is_empty());
        write_ranges(&path, &Ranges::new()).unwrap();
        fs::write(
            &path,
            "# c\nroot:1:5\nbad:x:1\nfoo:100000:65536\n old:200000:1:extra \rshort:1\n",
        )
        .unwrap();
        let ranges = read_ranges(&path).unwrap();
        assert!(collision_free(&ranges));
        write_ranges(&path, &ranges).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "foo:100000:65536\nold:200000:1\nroot:1:5\n"
        );
        fs::write(&path, "a:100000:65536\nb:165535:65536\n").unwrap();
        let check = |more: &str| subuid_alloc(&words(&format!("--check --subuid {path} {more}")));
        assert_eq!(check("--subgid /nonexistent"), 1);
        fs::write(&path, b"\xff:1:2\n").unwrap();
        let sync = format!("--sync --subuid {path} --subgid {path}.g");
        assert_eq!(subuid_alloc(&words(&sync)), 1);
        assert!(!Path::new(&format!("{path}.g")).exists());
        assert_eq!(fs::read(&path).unwrap(), b"\xff:1:2\n");
    }

    #[test]
    fn a_reply_of_the_wrong_shape_is_not_an_empty_summary() {
        let message = |content| json!({"choices": [{"message": {"content": content}}]});
        assert_eq!(content(&message(json!("a"))), Some("a"));
        for blank in [
            json!({}),
            json!({"choices": []}),
            json!({"choices": [{}]}),
            message(json!(null)),
        ] {
            assert_eq!(content(&blank), Some(""), "{blank}");
        }
        for bad in [
            json!([]),
            json!({"choices": {"a": 1}}),
            json!({"choices": ["x"]}),
            json!({"choices": [{"message": "x"}]}),
            message(json!([{"type": "text", "text": "x"}])),
        ] {
            assert_eq!(content(&bad), None, "{bad}");
        }
    }

    #[test]
    fn a_failed_completion_is_retried_and_thinking_is_dropped() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let lane = Lane {
            endpoint: format!("http://{}/v1/", server.server_addr()),
            model: "small".into(),
            timeout: Duration::from_secs(5),
        };
        let worker = std::thread::spawn(move || {
            let reply = r#"{"choices":[{"message":{"content":"<think>a</think>\n One. "}}]}"#;
            let mut asked = Vec::new();
            for (status, text) in [(500, "no"), (200, reply)] {
                let mut request = server.recv().unwrap();
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                asked.push((request.url().to_owned(), Json::parse(&body).unwrap()));
                let answer = tiny_http::Response::from_string(text).with_status_code(status);
                request.respond(answer).unwrap();
            }
            asked
        });
        assert_eq!(lane.chat("sum", "doc").unwrap(), "One.");
        let asked = worker.join().unwrap();
        assert_eq!(asked[0], asked[1]);
        assert_eq!(asked[0].0, "/v1/chat/completions");
        assert_eq!(
            asked[0].1.get("model").and_then(Json::as_str),
            Some("small")
        );
    }
}
