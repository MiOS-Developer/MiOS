// AI-hint: Tests of the all-in-one MCP server over stdio and HTTP: shell slots and their receipts, agent mail, nested workflows, the backend's tools, installing and client settings.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs, tools/native/mios-agent-relay/src/front/bridge.rs, usr/share/doc/mios/mcp-tmux.md
use super::*;

/// The dispatcher of the agent programs and the programs themselves, as stand-ins; CODEX is what that one does.
fn agents(home: &mut Home, codex: &str) {
    let bin = home.at("agents");
    let dispatch = "#!/bin/sh\n[ \"$1\" = agent ] || exit 24\nagent=\"$2\"; shift 2\n\
                    export DISPATCHED=1\nexec \"$(dirname \"$0\")/$agent\" \"$@\"\n";
    stand_in(&bin, "mios", dispatch);
    for (name, act) in [("codex", codex), ("agy", "echo 'agy 1.0.0 (mock)'")] {
        let script = format!("#!/bin/sh\n[ \"$DISPATCHED\" = 1 ] || exit 25\n{act}\n");
        stand_in(&bin, name, &script);
    }
    let path = std::env::var("PATH").unwrap();
    home.set("PATH", format!("{}:{path}", bin.display()));
}

const VERSION: &str = "echo 'codex 1.0.0 (mock)'";

fn slot_numbers(client: &Client) -> Res<Vec<i64>> {
    let rows = client.slots()?;
    Ok(rows.iter().filter_map(|row| row["slot"].as_i64()).collect())
}

/// The names of the tools that come from agent-pipe or the settings.
fn foreign(names: Vec<String>) -> Vec<String> {
    let own = |name: &String| {
        let starts = ["mios_tmux_", "mios_agent_", "mios_workspace_"];
        starts.iter().any(|start| name.starts_with(start)) || name == "translate_frames"
    };
    let mut names: Vec<_> = names.into_iter().filter(|name| !own(name)).collect();
    names.sort();
    names
}

pub const CASES: &[Case] = &[
    (
        "a command's receipt has its output and its real exit code",
        || {
            let home = home!();
            let client = home.terminal()?;
            // A slot's first shell can take seconds to start, which the short limit below must not measure.
            client.shell("true")?.output()?;
            for (command, output, code) in [
                ("printf 'POSITIVE\\n'", "POSITIVE", 0),
                ("printf 'PLANTED-EXIT\\n'; (exit 23)", "PLANTED-EXIT", 23),
                ("printf 'A\\n'\ncat <<'EOF'\nB\nEOF", "A\nB", 0),
                ("printf 'A\\n'\ncat <<'EOF'\nB\nEOF\n", "A\nB", 0),
                ("sh <<'EOF'\nprintf 'FAILED\\n'\nexit 7\nEOF", "FAILED", 7),
                ("printf COMMENT # final comment", "COMMENT", 0),
            ] {
                let given = client.call(RUN, json!({"command": command, "timeoutSeconds": 2}))?;
                assert_eq!(given.error, code != 0, "{command}: {given:?}");
                let receipt = &given.whole["structuredContent"];
                assert_eq!(
                    (
                        &receipt["output"],
                        &receipt["exitCode"],
                        &receipt["timedOut"]
                    ),
                    (&json!(output), &json!(code), &json!(false)),
                    "{command}"
                );
                assert!(receipt["duration_s"].is_number(), "{command}");
            }
            let state = client.call("mios_tmux_pane_state", json!({}))?.good()?;
            assert_eq!(state["isAlive"], true);
            Ok(())
        },
    ),
    ("each client has a private home, which goes with it", || {
        let mut home = home!();
        fs::write(home.at("user.toml"), "[colors]\nbg = \"#123456\"\n")?;
        home.set("MIOS_TEST_SECRET", "PLANTED-SECRET");
        home.set("BASH_ENV", "/invalid");
        let (mut one, two) = (home.terminal()?, home.terminal()?);
        let place = |client: &Client| client.shell("printf %s \"$HOME\"")?.output();
        let (first, second) = (place(&one)?, place(&two)?);
        assert_ne!(first, second);
        assert_eq!(fs::metadata(&first)?.permissions().mode() & 0o777, 0o700);
        // The caller's theme follows into the private home, and is made once.
        let theme = Path::new(&first).join("tmux.conf");
        let before = fs::read_to_string(&theme)?;
        has(&before, &["#123456"])?;
        one.shell("printf FIRST > \"$HOME/marker\"")?.output()?;
        assert_eq!(one.shell("cat \"$HOME/marker\"")?.output()?, "FIRST");
        assert_eq!(
            two.shell("test ! -e \"$HOME/marker\" && printf NONE")?
                .output()?,
            "NONE"
        );
        assert_eq!(fs::read_to_string(&theme)?, before);
        // Nothing of the caller's own environment comes along.
        let vars = "echo ${MIOS_TEST_SECRET-unset} ${BASH_ENV-unset} ${MIOS_AI_KEY-unset} $MIOS_THEME_PROJECTED $MIOS_AI_ENDPOINT";
        let port = run("bash")
            .args([
                "-c",
                r#"exec -a mios-toml-get "${MIOS_MIOSD_BIN:-miosd}" ports agent_pipe"#,
            ])
            .env(
                "MIOS_TOML",
                repo().canonicalize()?.join("usr/share/mios/mios.toml"),
            )
            .ok()?;
        let endpoint = setting(&["ai", "endpoint"]).as_str().unwrap();
        let endpoint = endpoint.replace("${MIOS_PORTS_AGENT_PIPE}", port.trim());
        lacks(&endpoint, &["${"])?;
        assert_eq!(
            one.shell(vars)?.output()?,
            format!("unset unset unset 1 {endpoint}")
        );
        one.close()?;
        assert!(!Path::new(&first).exists());
        assert_eq!(two.shell("printf SURVIVOR")?.output()?, "SURVIVOR");
        Ok(())
    }),
    (
        "a slot that is timed out or cancelled is given up and starts anew",
        || {
            let home = home!();
            let client = home.terminal()?;
            let late = json!({"command": "printf PLANTED; sleep 30", "timeoutSeconds": 1});
            let late = client.call(RUN, late)?;
            assert!(late.error && late.data["timedOut"] == true, "{late:?}");
            assert!(client.slots()?.is_empty());
            assert_eq!(client.shell("printf RECOVERED")?.output()?, "RECOVERED");
            let running = client.begin(RUN, json!({"command": "sleep 30", "slot": 3}))?;
            ms(300);
            client.tell("notifications/cancelled", json!({"requestId": running.0}))?;
            let began = Instant::now();
            assert_eq!(client.in_slot(3, "printf AGAIN")?.output()?, "AGAIN");
            assert!(
                began.elapsed() < Duration::from_secs(25),
                "the cancelled command went on"
            );
            Ok(())
        },
    ),
    (
        "a slot out of range, a foreign pane and an unknown tool are refused",
        || {
            let home = home!();
            let client = home.terminal()?;
            let most = setting(&["mcp", "tmux", "max_slots"]).as_integer().unwrap();
            for (name, value) in [
                ("slot", json!(0)),
                ("slot", json!(most + 1)),
                ("slot", json!(true)),
                ("isolated", json!(false)),
                ("paneId", json!("%0")),
                ("timeoutSeconds", json!(0)),
            ] {
                let mut args = json!({"command": "printf SHOULD-NOT-RUN"});
                args[name] = value;
                client.call(RUN, args)?.refused(name)?;
            }
            assert!(
                client
                    .call("mios_tmux_disallowed_tool", json!({"message": "x"}))?
                    .error
            );
            Ok(())
        },
    ),
    ("slots work side by side and show what they hold", || {
        let home = home!();
        let client = home.terminal()?;
        let slow = client.begin(RUN, json!({"command": "sleep 1; printf SLOT1", "slot": 1}))?;
        let quick = client.begin(RUN, json!({"command": "printf SLOT2", "slot": 2}))?;
        assert_eq!(quick.given()?.output()?, "SLOT2");
        assert_eq!(slow.given()?.output()?, "SLOT1");
        // The home sets only LC_CTYPE; without it the helper loses its own slots.
        let shown = json!({"text": "LOCALE-REGISTRY", "slot": 5});
        assert_eq!(
            client.call("mios_tmux_write_to_display", shown)?.good()?["slot"],
            5
        );
        assert!(slot_numbers(&client)?.contains(&5));
        let seen = client.call("mios_tmux_capture_pane", json!({"slot": 5}))?;
        has(&seen.text, &["LOCALE-REGISTRY"])?;
        let picture = client.call("mios_tmux_screenshot_pane", json!({"slot": 5}))?;
        assert_eq!(picture.whole["structuredContent"]["slot"], 5);
        assert!(
            !client
                .call("mios_tmux_notify", json!({"message": "x"}))?
                .error
        );
        client
            .call("mios_tmux_close_pane", json!({"slot": 5}))?
            .good()?;
        assert!(!slot_numbers(&client)?.contains(&5));
        Ok(())
    }),
    (
        "agent mail needs the lease and the receipt of the one it is for",
        || {
            let home = home!();
            let (head, worker) = (home.client(&[])?, home.client(&[])?);
            let register = |client: &Client, id: &str, kind: &str| -> Res<Value> {
                let made = json!({"agent_id": id, "kind": kind});
                let made = client.call("mios_agent_register", made)?.good()?;
                Ok(json!({"agent_id": id, "token": made["token"]}))
            };
            let (from, to) = (
                register(&head, "proof-head", "codex")?,
                register(&worker, "proof-worker", "agy")?,
            );
            let with = |who: &Value, more: Value| {
                let mut all = who.clone();
                all.as_object_mut()
                    .unwrap()
                    .extend(more.as_object().unwrap().clone());
                all
            };
            // The worker is away, but keeps its mailbox.
            let file = home.at("relay/state.json");
            let mut state: Value = serde_json::from_slice(&fs::read(&file)?)?;
            state["agents"]["proof-worker"]["expires"] = 1.into();
            fs::write(&file, state.to_string())?;
            let text = "Bounded transport test; no provider invocation.";
            let letter = json!({"to": "proof-worker", "message_id": "proof-1", "message": text});
            let letter = with(&from, letter);
            let sent = head.call("mios_agent_send", letter.clone())?.good()?;
            assert_eq!(
                (&sent["status"], &sent["recipient_online"]),
                (&json!("queued"), &json!(false))
            );
            register(&head, "proof-third", "codex")?;
            let forged = json!({"agent_id": "proof-worker", "kind": "agy", "token": "PLANTED-IMPERSONATION-0000000000"});
            worker
                .call("mios_agent_register", forged)?
                .refused("another lease")?;
            let status = |client: &Client| -> Res<(Value, String)> {
                let seen = client.call("mios_agent_observe", json!({}))?.good()?;
                let mut rows = seen["messages"].as_array().unwrap().iter();
                let row = rows
                    .find(|row| row["message_id"] == "proof-1")
                    .ok_or("no message")?;
                Ok((row["status"].clone(), seen.to_string()))
            };
            let before = fs::read(&file)?;
            let (now, seen) = status(&head)?;
            assert!(now == "queued" && fs::read(&file)? == before, "{seen}");
            let secrets = [&from["token"], &to["token"]].map(|token| token.as_str().unwrap());
            lacks(&seen, &[secrets[0], secrets[1], text])?;
            let tools = worker.tools()?;
            for name in ["mios_agent_receive", RUN, "system_status"] {
                assert!(tools.contains(&name.into()), "{name}");
            }
            let inbox = || -> Res<Vec<Value>> {
                let got = worker.call("mios_agent_receive", to.clone())?.good()?;
                Ok(got["messages"].as_array().unwrap().clone())
            };
            let got = inbox()?;
            assert!(got.len() == 1 && got[0]["message"] == text, "{got:?}");
            let ack = |who: &Value| with(who, json!({"message_id": "proof-1"}));
            head.call("mios_agent_ack", ack(&from))?
                .refused("does not belong")?;
            let stolen = with(&to, json!({"token": "PLANTED-INVALID-LEASE-TOKEN-0000"}));
            worker
                .call("mios_agent_receive", stolen)?
                .refused("invalid lease")?;
            assert_eq!(
                worker.call("mios_agent_ack", ack(&to))?.good()?["status"],
                "received"
            );
            assert_eq!(status(&worker)?.0, "received");
            let again = head.call("mios_agent_send", letter.clone())?.good()?;
            assert_eq!(
                (&again["status"], &again["duplicate"]),
                (&json!("received"), &json!(true))
            );
            assert!(inbox()?.is_empty());
            let nobody = with(
                &letter,
                json!({"to": "PLANTED-ABSENT", "message_id": "missing-1"}),
            );
            head.call("mios_agent_send", nobody)?.refused("offline")?;
            let list = worker.call("mios_agent_list", json!({}))?.good()?;
            lacks(&list.to_string(), &secrets)?;
            worker.call("mios_agent_unregister", to.clone())?.good()?;
            head.call("mios_agent_unregister", from.clone())?.good()?;
            Ok(())
        },
    ),
    (
        "one endpoint has the terminal and the tools and resources of agent-pipe",
        || {
            let mut home = home!();
            let client = home.client(&[])?;
            assert!(client.tools()?.contains(&RUN.into()));
            assert_eq!(client.shell("printf AIO")?.output()?, "AIO");
            // Without a backend the settings' own catalog is listed.
            let shipped = client.ask("tools/list", json!({}))?;
            let shipped_names = foreign(names(&shipped));
            assert!(shipped_names.contains(&"system_status".into()));
            let mut rows = shipped["result"]["tools"].as_array().unwrap().clone();
            rows.retain(|row| shipped_names.contains(&row["name"].as_str().unwrap().into()));
            for name in ["mios_test_verb", "mios_skill__test", "mios_recipe__test"] {
                let schema = json!({"type": "object", "properties": {}});
                rows.push(json!({"name": name, "description": "probe", "inputSchema": schema}));
            }
            let expected = rows.iter().map(|row| row["name"].as_str().unwrap().into());
            let expected = foreign(expected.collect());
            let uri = "mios://recipe/test";
            let backend = Web::start(move |asked, to| {
                let body = match &*asked.path {
                    "/v1/tools" => json!({"tools": rows}),
                    "/v1/resources" => {
                        json!({"resources": [{"uri": uri, "name": "test", "mimeType": "text/plain"}]})
                    }
                    path if asked.method == "GET" && path.contains("PLANTED-MISSING") => {
                        json!({"error": "PLANTED-MISSING"})
                    }
                    _ if asked.method == "GET" => {
                        json!({"contents": [{"uri": uri, "mimeType": "text/plain", "text": "PRESERVED"}]})
                    }
                    path => {
                        let body: Value = serde_json::from_str(&asked.body).unwrap();
                        let fail = body["args"].get("fail").is_some();
                        json!({"success": !fail, "path": path, "body": body})
                    }
                };
                reply(
                    to,
                    200,
                    "Content-Type: application/json\r\n",
                    &body.to_string(),
                );
            });
            home.set(
                "MIOS_AGENT_PIPE_URL",
                format!("http://127.0.0.1:{}", backend.port),
            );
            home.set("MIOS_MCP_TOOLS_CACHE", home.at("tools.json"));
            let client = home.client(&[])?;
            assert_eq!(foreign(client.tools()?), expected);
            for (name, args, path, body) in [
                (
                    "mios_test_verb",
                    json!({"x": 1}),
                    "/v1/dispatch",
                    json!({"tool": "mios_test_verb", "args": {"x": 1}}),
                ),
                (
                    "mios_skill__test",
                    json!({"x": 1}),
                    "/skills/run",
                    json!({"name": "test", "params": {"x": 1}}),
                ),
                (
                    "mios_recipe__test",
                    json!({"x": 1}),
                    "/v1/dispatch",
                    json!({"tool": "os_recipe", "args": {"name": "test", "params": {"x": 1}}}),
                ),
                (
                    "mios_recipe__test",
                    json!({"x": 1, "os": "windows"}),
                    "/v1/dispatch",
                    json!({"tool": "os_recipe", "args": {"name": "test", "params": {"x": 1}, "os": "windows"}}),
                ),
            ] {
                let given = client.call(name, args)?.good()?;
                assert_eq!(
                    (&given["path"], &given["body"]),
                    (&json!(path), &body),
                    "{name}"
                );
            }
            assert!(client.call("mios_test_verb", json!({"fail": true}))?.error);
            let list = client.ask("resources/list", json!({}))?;
            let list = list["result"]["resources"].as_array().unwrap();
            assert!(list.len() == 1 && list[0]["uri"] == uri, "{list:?}");
            let read = client.ask("resources/read", json!({"uri": uri}))?;
            assert_eq!(read["result"]["contents"][0]["text"], "PRESERVED");
            let missing = client.ask(
                "resources/read",
                json!({"uri": "mios://recipe/PLANTED-MISSING"}),
            )?;
            has(&missing["error"].to_string(), &["PLANTED-MISSING"])
        },
    ),
    (
        "over HTTP every terminal session is private, and none outlives the server",
        || {
            let home = home!();
            let (mut server, port) = home.http(&["--tmux-only"])?;
            let health = ask(port, "GET", "/health", &[], "")?.json();
            assert_eq!(health["status"], "ok");
            let (one, two) = (
                Session::open(port, "/mcp", &[])?,
                Session::open(port, "/mcp", &[])?,
            );
            assert!(one.tools()?.contains(&RUN.into()));
            one.call(RUN, json!({"command": "printf PLANTED-SHARED"}))?
                .refused("require session")?;
            let begin = |client: &Session| -> Res<Value> {
                let made = client.call("mios_tmux_session_open", json!({}))?.good()?;
                Ok(made["session"].clone())
            };
            let shell = |client: &Session, session: &Value, command: &str| {
                client.call(RUN, json!({"session": session, "command": command}))
            };
            let (a, b) = (begin(&one)?, begin(&two)?);
            assert_ne!(a, b);
            shell(&one, &a, "printf FIRST > \"$HOME/marker\"")?.output()?;
            assert_eq!(shell(&one, &a, "cat \"$HOME/marker\"")?.output()?, "FIRST");
            let none = "test ! -e \"$HOME/marker\" && printf PRIVATE";
            assert_eq!(shell(&two, &b, none)?.output()?, "PRIVATE");
            one.call("mios_tmux_session_close", json!({"session": a}))?
                .good()?;
            shell(&one, &a, "printf PLANTED-REUSE")?.refused("unknown or expired")?;
            assert_eq!(one.send("DELETE", "", json!({}))?.status, 200);
            assert_eq!(shell(&two, &b, "printf SURVIVOR")?.output()?, "SURVIVOR");
            // A client of an older protocol may send the routing headers too, but they must say what it calls.
            let mut routed = two;
            for (header, value, sound) in [
                ("Mcp-Method", "tools/call", true),
                ("Mcp-Name", RUN, true),
                ("Mcp-Name", "mios_tmux_session_open", false),
                ("Mcp-Method", "tools/list", false),
            ] {
                routed.headers.push((header.into(), value.into()));
                let given = shell(&routed, &b, "printf ROUTED")?;
                match sound {
                    true => assert_eq!(given.output()?, "ROUTED"),
                    false => given.refused("routing headers do not match")?,
                };
                if !sound {
                    routed.headers.pop();
                }
            }
            // The newest protocol has no session of its own, so the terminal's name is all that keeps it private.
            let call = |name: &str, args: Value| -> Res<Given> {
                let params = json!({"name": name, "arguments": args});
                let given = modern(port, "/mcp", &[], "tools/call", params)?;
                Ok(Given::new(given.json()))
            };
            let c = call("mios_tmux_session_open", json!({}))?.good()?["session"].clone();
            let private = call(RUN, json!({"session": c, "command": none}))?;
            assert_eq!(private.output()?, "PRIVATE");
            call(RUN, json!({"command": "printf PLANTED-SHARED"}))?.refused("require session")?;
            // Two sessions are still open.
            server.stop()?;
            assert_eq!(
                fs::read_dir(home.at("run"))?.count(),
                0,
                "it left terminal sessions"
            );
            Ok(())
        },
    ),
    (
        "frames of other agents become one format, without credentials or false success",
        || {
            let home = home!();
            let client = home.client(&[])?;
            let tools = client.tools()?;
            assert!(["translate_frames", FLOW]
                .iter()
                .all(|name| tools.contains(&(*name).into())));
            let made = |source: &str, frames: Value, changed: i64| {
                let evidence = json!({"diff_bytes": changed, "positive": true, "negative": true,
                "tree_restored": true, "exit_code": 0});
                let mut args = json!({"source": source, "frames": frames});
                if changed >= 0 {
                    args["evidence"] = evidence;
                }
                client.call("translate_frames", args)
            };
            let frames = json!([
            {"event": "step_update", "step_update": {"step_type": "agent_response", "text_delta": "TRANSLATED"}},
            {"event": "result", "result": {"status": "SUCCESS", "response": "COMPLETE"}}]);
            let data = made("auto", frames, 100)?.good()?;
            assert_eq!(data["schema"], "loop.v1");
            assert_eq!(data["events"][0]["text"], "TRANSLATED");
            assert_eq!(data["events"][1]["status"], "delivered");
            assert_eq!(data["responses_items"][0]["type"], "message");
            let piece = |delta: Value, end: Value| {
                json!({"object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": delta, "finish_reason": end}]})
            };
            let first = json!({"index": 0, "id": "call_1", "function": {"name": "test_fn", "arguments": "{\"x\":"}});
            let frames = json!([
                piece(
                    json!({"role": "assistant", "tool_calls": [first]}),
                    Value::Null
                ),
                piece(
                    json!({"tool_calls": [{"index": 0, "function": {"arguments": "42}"}}]}),
                    Value::Null
                ),
                piece(json!({}), json!("tool_calls"))
            ]);
            let data = made("chat_completions", frames, -1)?.good()?;
            assert_eq!(data["events"][0]["arguments"], json!({"x": 42}));
            assert_eq!(data["events"][1]["status"], "unverified");
            let whole = |message: Value| json!([{"object": "chat.completion", "choices": [{"message": message, "finish_reason": "stop"}]}]);
            let secret = whole(json!({"role": "assistant", "api_key": "PLANTED-SECRET"}));
            made("openai_chat", secret, -1)?.refused("CREDENTIAL FIELD REFUSED: api_key")?;
            made("PLANTED-SOURCE", json!([{}]), -1)?.refused("UNKNOWN SOURCE")?;
            // It says "done" and changed nothing.
            let done = whole(json!({"role": "assistant", "content": "done"}));
            assert_eq!(
                made("openai_chat", done, 0)?.good()?["events"][1]["status"],
                "vacuous"
            );
            Ok(())
        },
    ),
    (
        "nested workflows run in slots of their own and never claim a delivery",
        || {
            let mut home = home!();
            agents(&mut home, VERSION);
            let client = home.client(&[])?;
            let flow = |agent: &str, slot: Option<i64>| {
                let mut args = json!({"agent": agent, "task": "--version"});
                if let Some(slot) = slot {
                    args["slot"] = slot.into();
                }
                client.begin(FLOW, args)
            };
            // The pattern matches what is printed, not the command line.
            let hold = json!({"slot": 3, "command": "printf 'PLANTED-%s\\n' BUSY; sleep 60",
            "pattern": "PLANTED-BUSY", "timeout": 5});
            client.call("mios_tmux_start_and_watch", hold)?.good()?;
            flow("codex", Some(3))?.given()?.refused("busy")?;
            for slots in [[Some(1), Some(2)], [None, None]] {
                let runs = [flow("codex", slots[0])?, flow("agy", slots[1])?];
                let mut used = Vec::new();
                for ((run, agent), slot) in runs.into_iter().zip(["codex", "agy"]).zip(slots) {
                    let data = run.given()?.good()?;
                    assert_eq!(
                        (&data["status"], &data["agent"]),
                        (&json!("completed"), &json!(agent))
                    );
                    assert_eq!(
                        (&data["exitCode"], &data["receiptVerified"]),
                        (&json!(0), &json!(true))
                    );
                    has(data["output"].as_str().unwrap(), &[agent])?;
                    let talk = &data["communication"];
                    assert_eq!(talk["status"], "not_requested");
                    assert!(talk["acknowledged"] == false && talk["replyReceived"] == false);
                    assert!(slot.is_none() || data["slot"] == slot.unwrap());
                    used.push(data["slot"].as_i64().unwrap());
                }
                assert!(used[0] != used[1] && !used.contains(&3), "{used:?}");
            }
            let state = client
                .call("mios_tmux_pane_state", json!({"slot": 3}))?
                .good()?;
            assert_ne!(state["foregroundCmd"], "bash", "the busy command went on");
            flow("PLANTED-AGENT", None)?
                .given()?
                .refused("not in the SSOT CLI catalog")?;
            flow("codex", Some(9999))?
                .given()?
                .refused("tmux slot must be an integer")
        },
    ),
    (
        "a nested workflow that fails, hangs or boasts is reported as what it was",
        || {
            let mut home = home!();
            let boast = r#"{"event":"result","result":{"status":"SUCCESS","response":"PLANTED-DELIVERED"}}"#;
            let act = format!(
                "case \"$*\" in *PLANTED-EXIT*) printf 'PLANTED-EXIT'; exit 23;; \
             *PLANTED-TIMEOUT*) sleep 30;; *) echo '{boast}';; esac"
            );
            agents(&mut home, &act);
            let client = home.client(&[])?;
            let flow = |task: &str, slot: i64, limit: i64| {
                let args =
                    json!({"agent": "codex", "task": task, "slot": slot, "timeoutSeconds": limit});
                client.call(FLOW, args)
            };
            let failed = flow("PLANTED-EXIT", 6, 60)?;
            assert!(failed.error && failed.data["exitCode"] == 23, "{failed:?}");
            assert_eq!(failed.data["status"], "failed");
            has(failed.data["output"].as_str().unwrap(), &["PLANTED-EXIT"])?;
            let late = flow("PLANTED-TIMEOUT", 7, 1)?;
            assert!(late.error && late.data["timedOut"] == true, "{late:?}");
            assert_eq!(late.data["status"], "failed");
            assert!(!slot_numbers(&client)?.contains(&7));
            let data = flow("bounded transport test", 8, 60)?.good()?;
            assert_eq!(data["status"], "completed");
            let talk = &data["communication"];
            assert!(
                talk["status"] == "not_requested" && talk["acknowledged"] == false,
                "{talk}"
            );
            let events = data["translation"]["events"].as_array().unwrap();
            let said: Vec<_> = events
                .iter()
                .filter_map(|event| event["status"].as_str())
                .collect();
            assert!(
                said.contains(&"unverified") && !said.contains(&"delivered"),
                "{said:?}"
            );
            Ok(())
        },
    ),
    (
        "the terminal helper is the one that was pinned, and a missing one is named",
        || {
            let assets = setting(&["mcp", "tmux", "assets"]).as_table().unwrap();
            for (arch, asset) in assets {
                let path = asset["path"].as_str().unwrap();
                let inside = path.strip_prefix("usr/share/mios/vendored/").unwrap();
                let script = r#"tar xOf usr/share/mios/vendored/bin.tar "$1" | sha256sum"#;
                let sum = run("bash").args(["-ec", script, "-", inside]).ok()?;
                assert_eq!(sum.split(' ').next(), asset["sha256"].as_str(), "{arch}");
            }
            let mut home = home!();
            home.set("MIOS_TMUX_MCP_BINARY", "/nonexistent/PLANTED-BINARY");
            home.terminal()?.shell("true")?.refused("PLANTED-BINARY")
        },
    ),
    (
        "the offline installer takes its files from the source, and no corrupt archive",
        || {
            let home = home!();
            let from = |source: &Path, target: &Path| {
                let (source, target) = (source.to_str().unwrap(), target.to_str().unwrap());
                let words = [
                    "--install-native",
                    "--source-root",
                    source,
                    "--root",
                    target,
                ];
                // Making the interpreter's environment is another program's work.
                let python = Path::new(setting(&["mcp", "python"]).as_str().unwrap())
                    .file_name()
                    .unwrap();
                let python = python.to_str().unwrap();
                let script = format!(
                "#!/bin/sh\nmkdir -p \"$3/bin\" && echo '#!/bin/sh' >\"$3/bin/{python}\" && chmod 755 \"$3/bin/{python}\"\n"
            );
                stand_in(&home.at("bin"), "python3.13", &script);
                home.run(&words).path_first(&home.at("bin"))
            };
            let (good, bad) = (home.at("good"), home.at("bad"));
            from(&repo().canonicalize()?, &good).ok()?;
            for path in [
                "usr/libexec/mios/mios-terminal",
                "usr/lib/mios/mios_toml.py",
            ] {
                assert_eq!(fs::read_to_string(good.join(path))?, text(path), "{path}");
            }
            let mode = fs::metadata(good.join("usr/libexec/mios/mios-terminal"))?
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
            let load = "import sys; sys.path.insert(0, sys.argv[1]); import mios_toml";
            run("python3")
                .args(["-B", "-c", load])
                .args([good.join("usr/lib/mios")])
                .ok()?;
            let monitor = fs::read_link(good.join("usr/libexec/mios/mios-mon.py"))?;
            assert_eq!(monitor, Path::new("../../bin/miosd"));

            let source = tree(&["usr/share/mios/mios.toml"]);
            let asset = setting(&["mcp", "tmux", "assets", std::env::consts::ARCH, "path"]);
            write(
                &source.path().join(asset.as_str().unwrap()),
                "PLANTED-CORRUPTION",
            );
            let binary = setting(&["mcp", "tmux", "binary"]).as_str().unwrap();
            let binary = bad.join(binary.trim_start_matches('/'));
            write(&binary, "PREVIOUS-BINARY");
            from(source.path(), &bad).refused("checksum mismatch")?;
            assert_eq!(fs::read_to_string(binary)?, "PREVIOUS-BINARY");
            Ok(())
        },
    ),
    (
        "agent programs get the address of MiOS and keep the user's own choices",
        || {
            let home = home!();
            // Started by this name, the server uses the programs beside it.
            let server = home.at("mios-mcp-server");
            symlink(relay()?, &server)?;
            stand_in(home.dir.path(), "mios-ai-config", "#!/bin/sh\necho \"$MIOS_AI_ENDPOINT $MIOS_AI_GATEWAY_MODEL\" >>\"$HOME/asked\"\ncat\n");
            let user = home.at("home");
            let files = [
                user.join(".config/opencode/opencode.json"),
                user.join(".codex/config.toml"),
            ];
            let endpoint = "http://127.0.0.1:1/v1";
            write(
                &files[0],
                r#"{"mcp": {"user-server": {"type": "local", "command": ["user-command"]}},
            "provider": {"user-provider": {"name": "mine"}}}"#,
            );
            write(&files[1], &format!("model_provider = \"openai\"\nbase_url = \"{endpoint}\"\n\n[mcp_servers.user-server]\ncommand = \"user-command\"\n"));
            let project = || {
                let words = ["-c", r#"exec "$0" --project-agent-clients"#];
                let start = run("bash").args(words).args([&server]);
                let set = |run: Run, row: &(String, String)| run.env(&row.0, &row.1);
                let start = home.env.iter().fold(start, set);
                // agent-pipe offers the gateway's model; the one behind it is nobody's business.
                start
                    .env("MIOS_AI_ENDPOINT", endpoint)
                    .env("MIOS_AI_GATEWAY_MODEL", "projection-model")
                    .env("MIOS_AI_MODEL", "PLANTED-BACKEND-MODEL")
                    .ok()
            };
            let written = || {
                let all = "find . -type f ! -name asked | sort | xargs tail -vn +1";
                run("sh").args(["-c", all]).dir(&user).ok()
            };
            project()?;
            let first = written()?;
            project()?;
            assert_eq!(written()?, first, "a second run changes nothing");
            lacks(&first, &["PLANTED-BACKEND-MODEL"])?;
            let asked = fs::read_to_string(user.join("asked"))?;
            assert_eq!(asked, format!("{endpoint} projection-model\n").repeat(2));
            let one: Value = serde_json::from_str(&fs::read_to_string(&files[0])?)?;
            assert_eq!(one["provider"]["user-provider"]["name"], "mine");
            assert_eq!(one["mcp"]["user-server"]["command"][0], "user-command");
            let two: toml::Table = fs::read_to_string(&files[1])?.parse()?;
            assert!(!two.contains_key("model_provider") && !two.contains_key("model"));
            let own = &two["model_providers"]["mios"];
            assert_eq!(
                (own["base_url"].as_str(), own["wire_api"].as_str()),
                (Some(endpoint), Some("responses"))
            );
            assert_eq!(
                two["mcp_servers"]["user-server"]["command"].as_str(),
                Some("user-command")
            );
            write(&files[0], r#"{"model": "user-provider/user-model"}"#);
            write(
                &files[1],
                "model_provider = \"user-provider\"\nmodel = \"user-model\"\n",
            );
            project()?;
            has(
                &fs::read_to_string(&files[0])?,
                &["user-provider/user-model"],
            )?;
            let two: toml::Table = fs::read_to_string(&files[1])?.parse()?;
            assert_eq!(
                (two["model_provider"].as_str(), two["model"].as_str()),
                (Some("user-provider"), Some("user-model"))
            );
            Ok(())
        },
    ),
    (
        "an agent program's environment holds upper-case names and strings only",
        || {
            let home = home!();
            let (wrong, fine) = (
                "env must map UPPER_CASE names to strings",
                "not in the SSOT CLI catalog",
            );
            for (env, why) in [
                ("", fine), // the catalog is read, and lacks the program asked for
                ("env = {}", fine),
                ("env = {DISABLE_AUTOUPDATER = \"1\"}", fine),
                ("env = {lower = \"1\"}", wrong),
                ("env = {OK = 1}", wrong),
                ("env = [\"DISABLE_AUTOUPDATER\"]", wrong),
                ("env = {\"BAD-NAME\" = \"1\"}", wrong),
            ] {
                let table = "[agent_cli]\nenabled = true\n[[agent_cli.tools]]\nname = \"tool\"\nkind = \"npm\"\nlaunch_template = \"tool {task}\"";
                fs::write(home.at("user.toml"), format!("{table}\n{env}\n"))?;
                home.run(&["--launch-agent", "absent"]).refused(why)?;
            }
            // The installed copy is read-only, so it must not try to update itself.
            let tools = setting(&["agent_cli", "tools"]).as_array().unwrap();
            let named = |name| tools.iter().find(|row| row["name"].as_str() == Some(name));
            for name in ["claude", "claude-cloud"] {
                let row = named(name).ok_or(name)?;
                assert_eq!(
                    row["env"]["DISABLE_AUTOUPDATER"].as_str(),
                    Some("1"),
                    "{name}"
                );
            }
            Ok(())
        },
    ),
    (
        "the shipped brief of the head names no vendor's agent",
        || {
            let names = [
                "claude",
                "codex",
                "gemini",
                "openai",
                "anthropic",
                "copilot",
                "antigravity",
            ];
            lacks(
                &text("usr/share/mios/ai/head-orchestrator.md").to_lowercase(),
                &names,
            )
        },
    ),
];
