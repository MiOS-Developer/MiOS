// AI-hint: Tests of the mios command as a program: reports, layered AI settings, streamed answers, tool calls and time limits, against a stand-in gateway.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents/clis.rs, tools/native/mios-agent-relay/src/front/chat.rs, tools/native/mios-agent-relay/src/front/verbs.rs
use super::Get;
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    thread,
    time::Instant,
};

type Env<'a> = &'a [(&'a str, &'a str)];

/// What the stand-in gateway does with one request.
enum Reply {
    Stream(String),
    /// Starts a stream and hangs up in the middle.
    Cut(String),
    Down,
    /// Says nothing until the client gives up.
    Silent,
}
use Reply::*;

/// One delta of a streamed answer and, for the last, why it ended.
fn piece(delta: Value, reason: Option<&str>) -> String {
    let choice = json!({"index": 0, "delta": delta, "finish_reason": reason});
    let chunk = json!({"id": "f", "object": "chat.completion.chunk", "created": 1, "model": "f",
        "choices": [choice]});
    format!("data: {chunk}\n\n")
}
fn says(text: &str) -> String {
    piece(json!({"role": "assistant", "content": text}), None)
}
fn ends(reason: Option<&str>) -> String {
    piece(json!({}), reason) + "data: [DONE]\n\n"
}
fn answer(text: &str) -> Reply {
    Stream(says(text) + &ends(Some("stop")))
}
fn calls_tool(id: &str, name: &str) -> String {
    let function = json!({"name": name, "arguments": "{}"});
    let call = json!({"index": 0, "id": id, "type": "function", "function": function});
    piece(json!({"role": "assistant", "tool_calls": [call]}), None)
}

/// What one run of the command said and asked for.
struct Talk {
    code: i32,
    out: String,
    err: String,
    asked: Vec<Value>,
    tunnels: Vec<String>,
}

/// The command with settings, history and gateway of its own.
struct Chat {
    dir: tempfile::TempDir,
    set: Vec<(&'static str, String)>,
}

impl Chat {
    /// On the shipped settings.
    fn shipped() -> Chat {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).display().to_string();
        let ours = |name: &str| repo().join(name).display().to_string();
        write(&dir.path().join("share/ai/system.md"), "LOCAL_PROMPT\n");
        let set = vec![
            ("XDG_STATE_HOME", at("state")),
            ("MIOS_CLI_SESSION_ID", "fixture".into()),
            ("MIOS_SHARE_DIR", at("share")),
            ("MIOS_VENDOR_TOML", ours("usr/share/mios/mios.toml")),
            ("MIOS_VENDOR_TOML_D", ours("usr/lib/mios/mios.d")),
            ("MIOS_HOST_TOML", at("host/mios.toml")),
            ("MIOS_HOST_TOML_D", at("host/mios.d")),
            ("MIOS_USER_TOML", at("user/mios.toml")),
            ("MIOS_USER_TOML_D", at("user/mios.d")),
            ("MIOS_DB_AUTHORITATIVE", "0".into()),
            ("MIOS_AI_KEY", "offline-fixture".into()),
        ];
        Chat { dir, set }
    }
    /// On the shipped settings with a gateway of no known port.
    fn offline() -> Chat {
        let mut chat = Chat::shipped();
        chat.put("MIOS_AI_ENDPOINT", "http://offline.invalid/v1");
        chat.put("MIOS_AI_GATEWAY_MODEL", "fixture");
        chat
    }
    /// On small vendor settings whose port comes from its category.
    fn configured() -> Chat {
        let mut chat = Chat::shipped();
        chat.write("usr/share/mios/mios.toml", SMALL_VENDOR);
        let vendor = chat.at("usr/share/mios/mios.toml").display().to_string();
        let root = chat.dir.path().display().to_string();
        chat.set.retain(|(name, _)| *name != "MIOS_AI_KEY");
        chat.put("MIOS_TOML_ROOT", root);
        chat.put("MIOS_VENDOR_TOML", vendor);
        chat.put("MIOS_VENDOR_TOML_D", chat.at("none").display().to_string());
        chat
    }
    fn put(&mut self, name: &'static str, value: impl Into<String>) {
        self.set.push((name, value.into()));
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn write(&self, name: &str, text: &str) {
        write(&self.at(name), text);
    }
    fn with(&self, mut run: Run, env: Env) -> Run {
        for (name, value) in &self.set {
            run = run.env(name, value);
        }
        for (name, value) in env {
            run = run.env(name, value);
        }
        run
    }
    /// Asks once; request N gets reply N, and later ones the last.
    fn ask(&self, replies: &[Reply], env: Env) -> Get<Talk> {
        self.say(&["An opaque request."], replies, env)
    }
    fn say(&self, args: &[&str], replies: &[Reply], env: Env) -> Get<Talk> {
        // The command reaches every gateway through this one, as its HTTP proxy.
        let server = TcpListener::bind("127.0.0.1:0")?;
        let port = server.local_addr()?.port();
        let proxy = format!("http://127.0.0.1:{port}");
        let (asked, tunnels) = (Mutex::default(), Mutex::default());
        let over = AtomicBool::new(false);
        let done = thread::scope(|scope| {
            scope.spawn(|| {
                for link in server.incoming() {
                    if over.load(Ordering::SeqCst) {
                        break;
                    }
                    // A client that hangs up early is part of some cases.
                    let _ = link.and_then(|link| serve(link, replies, &asked, &tunnels));
                }
            });
            let run = native("mios-agent-relay").args(["run", "mios"]).args(args);
            let run = self.with(run, env);
            let done = run.env("http_proxy", &proxy).env("https_proxy", &proxy);
            let done = done.done();
            over.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(("127.0.0.1", port));
            done
        })?;
        Ok(Talk {
            code: done.code,
            out: done.out,
            err: done.err,
            asked: asked.into_inner()?,
            tunnels: tunnels.into_inner()?,
        })
    }
    /// The endpoint, model and key of the one request a prompt makes.
    fn connection(&self, env: Env) -> Get<[String; 3]> {
        let talk = self.ask(&[answer("Yes.")], env)?;
        assert_eq!((talk.code, talk.asked.len()), (0, 1), "{}", talk.err);
        let secret = env.iter().find(|(name, _)| *name == "MIOS_AI_KEY");
        if let Some((_, key)) = secret {
            lacks(&(talk.out + &talk.err), &[key])?;
        }
        let one = |path| talk.asked[0].pointer(path).unwrap().as_str().unwrap();
        let endpoint = one("/url").strip_suffix("/chat/completions").unwrap();
        let key = one("/key").strip_prefix("Bearer ").unwrap();
        Ok([endpoint, one("/body/model"), key].map(String::from))
    }
    /// The history of each saved session.
    fn saved(&self) -> Vec<Value> {
        let Ok(files) = fs::read_dir(self.at("state/mios/cli-sessions")) else {
            return vec![];
        };
        let files = files.map(|file| file.unwrap().path());
        let files = files.filter(|path| path.extension().is_some_and(|end| end == "json"));
        let read = |path| serde_json::from_str::<Value>(&fs::read_to_string(path).unwrap());
        files.map(|p| read(p).unwrap()["history"].take()).collect()
    }
}

fn serve(
    link: TcpStream,
    replies: &[Reply],
    asked: &Mutex<Vec<Value>>,
    tunnels: &Mutex<Vec<String>>,
) -> std::io::Result<()> {
    let mut from = BufReader::new(&link);
    let mut first = String::new();
    from.read_line(&mut first)?;
    let (mut size, mut key, mut line) = (0, String::new(), String::new());
    while from.read_line(&mut line)? > 2 {
        if let Some((name, value)) = line.trim().split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "content-length" => size = value.trim().parse().unwrap(),
                "authorization" => key = value.trim().into(),
                _ => {}
            }
        }
        line.clear();
    }
    let target = first.split(' ').nth(1).unwrap_or_default().to_string();
    let send = |status: &str, kind: &str, size: usize, body: &str| {
        write!(&link, "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {size}\r\nconnection: close\r\n\r\n{body}")
    };
    if first.starts_with("CONNECT") {
        tunnels.lock().unwrap().push(target);
        return send("502 No", "text/plain", 0, "");
    }
    let mut body = vec![0; size];
    from.read_exact(&mut body)?;
    let body: Value = serde_json::from_slice(&body)?;
    let number = {
        let mut asked = asked.lock().unwrap();
        asked.push(json!({"url": target, "key": key, "body": body}));
        asked.len()
    };
    let events = "text/event-stream";
    match replies.get(number - 1).or(replies.last()) {
        Some(Stream(text)) => send("200 OK", events, text.len(), text),
        Some(Cut(text)) => send("200 OK", events, 9999, text),
        Some(Silent) => {
            let began = Instant::now();
            from.read_to_end(&mut vec![])?;
            asked.lock().unwrap()[number - 1]["waited"] = json!(began.elapsed().as_secs_f64());
            Ok(())
        }
        Some(Down) | None => {
            let error =
                json!({"error": {"message": "fixture unavailable", "type": "server_error"}});
            let error = error.to_string();
            send("503 No", "application/json", error.len(), &error)
        }
    }
}

const SMALL_VENDOR: &str = r#"[ports]
stack_id=0
[ports.categories.agent]
base=17000
stride=2
members=["gateway", "agent_pipe"]
[ai]
endpoint="http://127.0.0.1:${MIOS_PORTS_AGENT_PIPE}/v1"
agent_model="Fixture Public"
model="fixture-base"
api_key="fixture-config-key"
[ai.cli]
max_retries=0
timeout_s=90.0
connect_timeout_s=5.0
"#;

fn port(name: &str) -> String {
    setting(&["ports", name]).to_string()
}

const CHAT: &[Case] = &[
    ("mios reports its version, health and status", || {
        let link = fs::read_link(repo().join("usr/bin/mios"))?;
        assert_eq!(link.file_name().unwrap(), "mios-agent-relay");
        let version = text("VERSION").trim();
        let read = |out: String| serde_json::from_str::<Value>(&out).unwrap();
        // Started as `mios`, the way the link starts it.
        let named = "exec() { builtin exec -a mios \"$@\"; }; set -- mios-agent-relay version --json; . tools/lib/native.sh";
        assert_eq!(
            read(run("bash").args(["-c", named]).ok()?)["version"],
            version
        );
        let mios = |verb: &str, format: &str| {
            native("mios-agent-relay").args(["run", "mios", verb, format])
        };
        let ours = |verb, format| mios(verb, format).env("MIOS_ROOT", repo()).ok();
        let seen = read(ours("version", "--json")?);
        assert_eq!(
            (&seen["version"], &seen["law_conformance"]),
            (&json!(version), &json!(16))
        );
        has(
            &ours("version", "--yaml")?,
            &[&format!("version: {version}"), "law_conformance: 16"],
        )?;
        let health = read(ours("health", "--json")?);
        assert_eq!(
            (&health["status"], &health["immutable_root"]),
            (&json!("healthy"), &json!(true))
        );
        // The live probe is a program of its own; the command shows the object it prints.
        let live = json!({"os": {"name": "fixture"}, "cpu": {"cores": 4}, "memory": {"total_mib": 1}, "services": {"failed": []}});
        let root = tempfile::tempdir()?;
        stand_in(
            root.path(),
            "usr/libexec/mios/mios-system-status",
            &format!("#!/bin/sh\necho '{live}'\n"),
        );
        assert_eq!(
            read(
                mios("status", "--json")
                    .env("MIOS_ROOT", root.path())
                    .ok()?
            ),
            live
        );
        Ok(())
    }),
    ("a streamed answer is printed and saved", || {
        let chat = Chat::offline();
        let text =
            says("Tool evidence. ") + &says("Here is the final answer.") + &ends(Some("stop"));
        let talk = chat.ask(&[Stream(text)], &[])?;
        assert_eq!((talk.code, talk.asked.len()), (0, 1), "{}", talk.err);
        has(&talk.out, &["Here is the final answer."])?;
        let saved = chat.saved();
        has(
            saved[0].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap(),
            &["Here is the final answer."],
        )
    }),
    (
        "the thinking of two machines prints in whole blocks",
        || {
            let think = |machine: &str, text: &str| {
                let delta = if text.is_empty() {
                    json!({})
                } else {
                    json!({"reasoning_content": text})
                };
                let kind = if text.is_empty() { "done" } else { "reasoning" };
                let who = json!({"id": machine, "kind": kind, "processor": "CPU", "machine": machine, "agent": format!("node:{machine}-cpu")});
                piece(delta, None).replace(
                    "\"choices\"",
                    &format!("\"mios_participant\":{who},\"choices\""),
                )
            };
            let text = [
                ("a", "\n[CPU] A1 "),
                ("b", "\n[CPU] B1 "),
                ("a", "A2 "),
                ("b", "B2 "),
                ("a", ""),
                ("b", ""),
            ];
            let text: String = text
                .iter()
                .map(|(machine, text)| think(machine, text))
                .collect();
            let talk =
                Chat::offline().ask(&[Stream(text + &says("Done.") + &ends(Some("stop")))], &[])?;
            assert_eq!(talk.code, 0, "{}", talk.err);
            has(
                &talk.err,
                &["[CPU · a · a-cpu] A1 A2 ", "[CPU · b · b-cpu] B1 B2 "],
            )?;
            assert_eq!(talk.err.matches("[CPU · a · a-cpu]").count(), 1);
            Ok(())
        },
    ),
    (
        "an answer that did not finish fails and is not saved",
        || {
            for (reason, text) in [
                (None, "partial"),
                (Some("length"), "partial"),
                (Some("content_filter"), "partial"),
                (Some("stop"), ""),
            ] {
                let chat = Chat::offline();
                let talk = chat.ask(&[Stream(says(text) + &ends(reason))], &[])?;
                assert_eq!(
                    (talk.code, chat.saved()),
                    (1, vec![]),
                    "{reason:?} {}",
                    talk.err
                );
            }
            Ok(())
        },
    ),
    (
        "a tool runs once, and only after its call is complete",
        || {
            let started = "[tool] inspect_fixture({})";
            let call = calls_tool("offline-call", "inspect_fixture");
            let complete = || Stream(call.clone() + &ends(Some("tool_calls")));
            for (last, code) in [
                (answer("A completed answer."), 0),
                (Stream(says("") + &ends(None)), 1),
            ] {
                let talk = Chat::offline().ask(&[complete(), last], &[])?;
                assert_eq!(
                    (
                        talk.code,
                        talk.asked.len(),
                        talk.out.matches(started).count()
                    ),
                    (code, 2, 1),
                    "{}",
                    talk.err
                );
                assert_eq!(talk.out.contains("A completed answer."), code == 0);
            }
            let talk = Chat::offline().ask(&[Stream(call.clone() + "data: [DONE]\n\n")], &[])?;
            assert_eq!(talk.code, 1);
            lacks(&talk.out, &[started])?;
            // The gateway goes away after the tool ran.
            let chat = Chat::offline();
            let talk = chat.ask(&[complete(), Down], &[])?;
            assert_eq!(
                (
                    talk.code,
                    talk.asked.len(),
                    talk.out.matches(started).count()
                ),
                (1, 2, 1),
                "{}",
                talk.err
            );
            let told = talk.asked[1]["body"]["messages"].as_array().unwrap();
            let told: Vec<_> = told
                .iter()
                .filter(|row| row["role"] == "tool")
                .map(|row| &row["tool_call_id"])
                .collect();
            assert_eq!((told, chat.saved()), (vec![&json!("offline-call")], vec![]));
            Ok(())
        },
    ),
    ("a failed request is repeated only when asked to", || {
        let chat = Chat::offline();
        let talk = chat.ask(&[Down], &[])?;
        assert_eq!((talk.code, talk.asked.len(), chat.saved()), (1, 1, vec![]));
        has(&talk.err, &["fixture unavailable"])?;
        let talk = chat.ask(
            &[Down, answer("A completed answer.")],
            &[("MIOS_AI_CLI_MAX_RETRIES", "1")],
        )?;
        assert_eq!((talk.code, talk.asked.len()), (0, 2), "{}", talk.err);
        has(&talk.out, &["A completed answer."])?;
        // Once part of an answer was shown, repeating would show it twice.
        let chat = Chat::offline();
        let talk = chat.ask(
            &[Cut(says("Partial answer."))],
            &[("MIOS_AI_CLI_MAX_RETRIES", "2")],
        )?;
        assert_eq!((talk.code, talk.asked.len(), chat.saved()), (1, 1, vec![]));
        assert_eq!(talk.out.matches("Partial answer.").count(), 1);
        Ok(())
    }),
    ("the time limits reach the request", || {
        // The last row leaves the number of repeats to the shipped settings.
        for (host, env, limits) in [
            (
                "max_retries=0\ntimeout_s=1.5\nconnect_timeout_s=2.0",
                &[][..],
                (2.0, 3.5),
            ),
            (
                "max_retries=0\ntimeout_s=12.5\nconnect_timeout_s=2.0",
                &[
                    ("MIOS_AI_CLI_TIMEOUT_S", "0.5"),
                    ("MIOS_AI_CLI_CONNECT_TIMEOUT_S", "0.25"),
                ],
                (0.25, 0.75),
            ),
            ("timeout_s=0.5\nconnect_timeout_s=0.5", &[], (0.5, 1.0)),
        ] {
            let mut chat = Chat::offline();
            chat.write("host/mios.toml", &format!("[ai.cli]\n{host}\n"));
            let seen = chat.at("curl-args");
            let script = format!(
                "#!/bin/sh\necho \"$@\" > '{}'\nPATH=${{PATH#*:}} exec curl \"$@\"\n",
                seen.display()
            );
            stand_in(&chat.at("bin"), "curl", &script);
            chat.put(
                "PATH",
                format!("{}:{}", chat.at("bin").display(), std::env::var("PATH")?),
            );
            let talk = chat.ask(&[answer("Yes.")], env)?;
            assert_eq!(talk.code, 0, "{}", talk.err);
            let seen = fs::read_to_string(seen)?;
            let limit = seen
                .split("--connect-timeout ")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            assert_eq!(limit.parse::<f64>()?, limits.0);
            fs::remove_dir_all(chat.at("state"))?;
            let began = Instant::now();
            let talk = chat.ask(&[Silent], env)?;
            let spent = began.elapsed().as_secs_f64();
            assert_eq!(
                (talk.code, talk.asked.len(), chat.saved()),
                (1, 1, vec![]),
                "a timeout is not repeated"
            );
            has(&talk.err, &["APITimeoutError"])?;
            // A busy machine starts the command late, so the gateway's own clock sets the upper bound.
            let waited = talk.asked[0]["waited"].as_f64().unwrap();
            assert!(
                spent >= limits.1 && waited < limits.1 + 8.0,
                "{spent}, {waited} for {limits:?}"
            );
        }
        Ok(())
    }),
    (
        "limits and connections that make no sense stop before any request",
        || {
            let refused = |chat: &Chat, env: Env, why: &str| {
                let talk = chat.ask(&[answer("Yes.")], env)?;
                assert_eq!(
                    (talk.code, talk.asked.len(), talk.tunnels.len()),
                    (2, 0, 0),
                    "{env:?} {}",
                    talk.err
                );
                has(&talk.err, &[why])?;
                // What it was given may be a secret, or the name of one.
                lacks(
                    &(talk.out + &talk.err),
                    &["panicked", "private-marker", "MIOS_MISSING_PRIVATE"],
                )
            };
            let offline = Chat::offline();
            for (name, values) in [
                ("MIOS_AI_CLI_MAX_RETRIES", &["-1", "0.5"][..]),
                ("MIOS_AI_CLI_TIMEOUT_S", &["0", "nan", "inf"]),
                ("MIOS_AI_CLI_CONNECT_TIMEOUT_S", &["-1", "not-seconds"]),
            ] {
                for value in values {
                    refused(&offline, &[(name, value)], "invalid AI configuration")?;
                }
            }
            let chat = Chat::configured();
            for (name, values) in [
                (
                    "MIOS_AI_ENDPOINT",
                    &[
                        "http://localhost:${MIOS_MISSING_PRIVATE}/v1",
                        "http://localhost:not-a-port/v1",
                        "http://localhost:99999/v1",
                        "https://private-marker@fixture.invalid/v1",
                        "https://fixture.invalid/v1?key=private-marker",
                    ][..],
                ),
                ("MIOS_AI_MODEL", &["${MIOS_MISSING_PRIVATE}"]),
                (
                    "MIOS_AI_KEY",
                    &["${MIOS_MISSING_PRIVATE}", "private-marker\nheader"],
                ),
            ] {
                for value in values {
                    refused(&chat, &[(name, value)], "invalid AI configuration")?;
                }
            }
            for field in ["endpoint", "agent_model", "api_key"] {
                let line = Regex::new(&format!("(?m)^{field}=.*$"))?;
                chat.write(
                    "usr/share/mios/mios.toml",
                    &line.replace(SMALL_VENDOR, format!("{field}=23")),
                );
                refused(&chat, &[], "must be a string")?;
            }
            // Help needs none of it.
            for env in [
                ("MIOS_AI_CLI_MAX_RETRIES", "-1"),
                ("MIOS_AI_ENDPOINT", "${MIOS_MISSING_PRIVATE}"),
            ] {
                let talk = offline.say(&["--help"], &[Down], &[env])?;
                assert_eq!((talk.code, talk.asked.len()), (0, 0), "{}", talk.err);
            }
            Ok(())
        },
    ),
    (
        "only the orchestrator goes without the local system prompt",
        || {
            let (pipe, hermes) = (port("agent_pipe"), port("hermes"));
            let local = |port: &str| format!("http://localhost:{port}/v1");
            // By default the command talks to the orchestrator, not to the gateway behind it.
            let talk = Chat::shipped().ask(&[answer("Yes.")], &[])?;
            assert_eq!(
                talk.asked[0]["url"],
                format!("{}/chat/completions", local(&pipe))
            );
            for (endpoint, env, prompted) in [
                (local(&pipe), ("MIOS_USER_LOCATION", "Toronto, ON"), false),
                // Part of the port is not the port.
                (
                    local(&pipe),
                    ("MIOS_PORTS_AGENT_PIPE", &pipe[..pipe.len() - 1]),
                    true,
                ),
                (local(&hermes), ("MIOS_USER_LOCATION", "Toronto, ON"), true),
            ] {
                let talk = Chat::offline()
                    .ask(&[answer("Yes.")], &[("MIOS_AI_ENDPOINT", &endpoint), env])?;
                assert_eq!(talk.code, 0, "{}", talk.err);
                let body = &talk.asked[0]["body"];
                let messages = body["messages"].as_array().unwrap();
                let system = messages.iter().position(|row| row["role"] == "system");
                assert_eq!(system, prompted.then_some(0), "{endpoint} {env:?}");
                if prompted {
                    has(messages[0]["content"].as_str().unwrap(), &["LOCAL_PROMPT"])?;
                }
                if env.0 == "MIOS_USER_LOCATION" {
                    assert_eq!(body["metadata"]["variables"]["USER_LOCATION"], env.1);
                }
            }
            Ok(())
        },
    ),
    (
        "the connection comes from the layers, then from the caller",
        || {
            let chat = Chat::configured();
            let vendor = [
                "http://127.0.0.1:17002/v1",
                "Fixture Public",
                "fixture-config-key",
            ];
            for (env, want) in [
                (&[][..], vendor),
                (
                    &[("MIOS_AI_KEY", "fixture-explicit-key")],
                    [vendor[0], vendor[1], "fixture-explicit-key"],
                ),
                (
                    &[
                        ("MIOS_AI_ENDPOINT", "http://localhost:8642/v1"),
                        ("MIOS_AI_MODEL", "Explicit Model"),
                        ("MIOS_AI_KEY", "fixture-explicit-key"),
                    ],
                    [
                        "http://localhost:8642/v1",
                        "Explicit Model",
                        "fixture-explicit-key",
                    ],
                ),
                (
                    &[
                        ("MIOS_AI_MODEL", "base-override"),
                        ("MIOS_AI_GATEWAY_MODEL", "Gateway Override"),
                    ],
                    [vendor[0], "Gateway Override", vendor[2]],
                ),
                (
                    &[("MIOS_PORTS_AGENT_PIPE", "20001")],
                    ["http://127.0.0.1:20001/v1", vendor[1], vendor[2]],
                ),
                (
                    &[(
                        "MIOS_AI_ENDPOINT",
                        "http://fixture.invalid:${MIOS_PORTS_AGENT_PIPE}/v1",
                    )],
                    ["http://fixture.invalid:17002/v1", vendor[1], vendor[2]],
                ),
            ] {
                assert_eq!(chat.connection(env)?, want, "{env:?}");
            }
            // Past a TLS tunnel nothing is visible, so the failure names the rest.
            let secure = "https://fixture.invalid:9443/openai/v1";
            let env = [
                ("MIOS_AI_ENDPOINT", secure),
                ("MIOS_AI_MODEL", "Explicit Model"),
                ("MIOS_AI_KEY", "fixture-explicit-key"),
            ];
            let talk = chat.ask(&[answer("Yes.")], &env)?;
            assert_eq!(
                (talk.code, talk.tunnels),
                (1, vec!["fixture.invalid:9443".to_string()])
            );
            has(
                &talk.err,
                &[&format!("endpoint: {secure}\n"), "model: Explicit Model\n"],
            )?;
            lacks(&(talk.out + &talk.err), &["fixture-explicit-key"])?;

            // The Python resolver reads the same settings the same way.
            let script = "import mios_toml\nfor name in ('MIOS_AI_ENDPOINT', 'MIOS_AI_AGENT_MODEL', 'MIOS_AI_API_KEY'):\n    print(mios_toml.resolved_export(name))";
            let library = repo().join("usr/lib/mios");
            let python = run("python3")
                .args(["-B", "-c", script])
                .env("PYTHONPATH", library)
                .env("MIOS_RESOLVER_NATIVE", "0");
            assert_eq!(
                chat.with(python, &[]).ok()?.lines().collect::<Vec<_>>(),
                vendor
            );

            let selected = chat.at("selected.toml");
            write(&selected, &SMALL_VENDOR.replace("17000", "21000"));
            let mut chat = chat;
            chat.set.retain(|(name, _)| *name != "MIOS_VENDOR_TOML");
            assert_eq!(
                chat.connection(&[("MIOS_TOML", selected.to_str().unwrap())])?[0],
                "http://127.0.0.1:21002/v1"
            );

            // A user fragment wins over the host, and an empty value over nothing.
            let chat = Chat::configured();
            for (name, port, model) in [
                ("host/mios.toml", 18000, "Host Public"),
                ("user/mios.d/80-connection.toml", 19000, "User Public"),
            ] {
                chat.write(
                    name,
                    &format!(
                        "[ports.categories.agent]\nbase={port}\n[ai]\nagent_model=\"{model}\"\n"
                    ),
                );
            }
            chat.write(
                "user/mios.d/90-empty.toml",
                "[ai]\nendpoint=\"\"\nagent_model=\"\"\n",
            );
            assert_eq!(
                chat.connection(&[])?[..2],
                ["http://127.0.0.1:19002/v1", "User Public"]
            );
            Ok(())
        },
    ),
];

#[test]
fn chat() {
    table(CHAT);
}
