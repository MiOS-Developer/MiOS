// AI-hint: Tests of the MCP servers a person adds for themselves, through the real MCP server, and of the agent snapshot the Portal status view reads.
// AI-related: tools/native/mios-agent-relay/src/front/federation.rs, tools/native/mios-agent-relay/src/front/agents.rs, usr/share/mios/mios.toml [mcp.federation]
use super::*;
use std::{fs, os::unix::fs::MetadataExt};

/// Notes its start in $MARK. Where $ASKED exists it offers its agents too, and notes there who asks.
const FIXTURE: &str = r#"[ -n "$MARK" ] && echo $$ >> "$MARK"
ok() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
while IFS= read -r line; do
  id=${line#*\"id\":}; id=${id%%[,\}]*}
  text=${line##*\"text\":\"}; text=${text%%\"*}
  case $line in
  *'"initialize"'*) ok '{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"s","version":"1"}}' ;;
  *tools/list*) more=; [ -e "$ASKED" ] && more=',{"name":"mios_agent_observe","inputSchema":{"type":"object","properties":{"scope":{"type":"string"}}}}'
    ok '{"tools":[{"name":"echo","description":"Echo text back.","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}},{"name":"env","inputSchema":{"type":"object"}}'"$more]}" ;;
  *'"name":"echo"'*) ok '{"content":[{"type":"text","text":"echo:'"$text"'"}]}' ;;
  *'"name":"env"'*) ok '{"content":[{"type":"text","text":"'"$(compgen -e | tr '\n' ,)"'"}]}' ;;
  *'"name":"mios_agent_observe"'*) echo "$line" >> "$ASKED"
    ok '{"content":[],"structuredContent":{"agent_total":1,"agents":[{"agent_id":"peer","online":true,"token":"PRIVATE"}],"messages":[],"panes":[],"sessions":[],"subagents":[],"errors":[]}}' ;;
  esac
done
"#;

/// A caller whose own settings add the fixture server; `more` goes into its table, `rest` after it.
fn caller(more: &str, rest: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    write(&at("fixture.sh"), FIXTURE);
    let user = format!(
        "[mcp.servers.fixture]\ncommand = \"/bin/bash\"\nargs = [{:?}]\nnamespace = \"fx_\"\nlabel = \"Fixture\"\n{more}\n\
         [mcp.servers.fixture.env]\nMARK = {:?}\nASKED = {:?}\nFX_DECLARED = \"yes\"\n[mcp.tmux]\nenabled = false\n{rest}\n",
        at("fixture.sh"), at("mark"), at("asked")
    );
    write(&at("user.toml"), &user);
    dir
}
fn starts(dir: &tempfile::TempDir) -> usize {
    let mark = fs::read_to_string(dir.path().join("mark"));
    mark.map_or(0, |text| text.lines().count())
}
/// The tools of the fixture server that a session is offered.
fn offered(listing: &Value) -> Vec<&str> {
    let mut names = names(listing);
    names.retain(|name| name.starts_with("fx_"));
    names
}

/// An HTTP server on a free port: whether it started the fixture before it had listened for two seconds.
const HTTP: &str = r#""$@" --http & door=$!; up=0
for ((n = 0; n < 400 && up < 20; n++)); do
  [ -s "$MARKED" ] && break
  (exec 3<>"/dev/tcp/127.0.0.1/$MIOS_PORTS_MCP") 2>/dev/null && up=$((up + 1))
  sleep .1
done
if [ -s "$MARKED" ]; then echo started; elif [ $up = 20 ]; then echo "only listened"; fi
kill $door; wait $door"#;

const FRONT_DOOR: &[Case] = &[
    ("the shipped policy bounds what a session starts", || {
        let policy = setting(&["mcp", "federation"]);
        for (key, value) in [
            ("enabled", true),
            ("serve_http", false),
            ("catalog_cache", true),
        ] {
            assert_eq!(policy[key].as_bool(), Some(value), "{key}");
        }
        for key in ["idle_stop_s", "restart_backoff_s"] {
            assert!(policy[key].as_integer() >= Some(1), "{key}");
        }
        Ok(())
    }),
    (
        "a caller's server is offered, called, and listed again without a start",
        || {
            let dir = caller("", "");
            let door = || server(dir.path(), TALK, &[]).env("DOOR_SECRET", "x");
            let seen = session(
                door(),
                &[
                    list(),
                    call("fx_echo", json!({"text": "door"})),
                    call("fx_env", json!({})),
                ],
            )?;
            assert_eq!(offered(&seen[0]), ["fx_echo", "fx_env"]);
            assert!(
                names(&seen[0]).contains(&"translate_frames"),
                "MiOS's own tools stay"
            );
            let said = |at: usize| seen[at]["content"][0]["text"].as_str().unwrap();
            assert_eq!(said(1), "echo:door");
            let env: Vec<_> = said(2).split(',').collect();
            assert!(
                env.contains(&"FX_DECLARED") && !env.contains(&"DOOR_SECRET"),
                "{env:?}"
            );
            assert_eq!(starts(&dir), 1);
            assert_eq!(offered(&session(door(), &[list()])?[0]).len(), 2);
            assert_eq!(starts(&dir), 1, "a session that only lists starts nothing");
            Ok(())
        },
    ),
    (
        "a policy that is off and a terminal-only session offer nothing",
        || {
            for (rest, args) in [
                ("[mcp.federation]\nenabled = false", &[][..]),
                ("", &["--tmux-only"]),
            ] {
                let dir = caller("", rest);
                let seen = session(server(dir.path(), TALK, args), &[list()])?;
                assert_eq!(offered(&seen[0]), Vec::<&str>::new(), "{rest} {args:?}");
                assert_eq!(starts(&dir), 0, "{rest} {args:?}");
            }
            Ok(())
        },
    ),
    (
        "the HTTP server starts a caller's server only with serve_http",
        || {
            for (allowed, want) in [(false, "only listened\n"), (true, "started\n")] {
                let dir = caller("", &format!("[mcp.federation]\nserve_http = {allowed}"));
                let free = std::net::TcpListener::bind("127.0.0.1:0")?;
                let port = free.local_addr()?.port().to_string();
                drop(free);
                let done = server(dir.path(), HTTP, &[])
                    .env("MARKED", dir.path().join("mark"))
                    .env("MIOS_PORTS_MCP", port)
                    .done()?;
                assert_eq!(done.out, want, "{allowed}: {}", done.err);
            }
            Ok(())
        },
    ),
    (
        "the status lists what is offered and fails for a broken declaration",
        || {
            let broken = "[mcp.servers.broken]\ncommand = \"/absent\"";
            for (rest, code, want) in [
                ("", 0, vec!["ready"]),
                (broken, 1, vec!["ready", "config-error"]),
            ] {
                let dir = caller("allowed_tools = [\"echo\"]", rest);
                let done = server(dir.path(), r#""$@""#, &["--federation-status"]).done()?;
                assert_eq!(done.code, code, "{}", done.err);
                let status: Value = serde_json::from_str(&done.out)?;
                assert_eq!(status["tools"], json!(["fx_echo"]));
                let rows = status["servers"].as_array().unwrap().iter();
                assert_eq!(
                    rows.map(|row| row["status"].clone()).collect::<Vec<_>>(),
                    want
                );
            }
            Ok(())
        },
    ),
    (
        "another machine's agents join the overview without their secrets",
        || {
            let dir = caller("", "");
            write(&dir.path().join("asked"), "");
            let out = server(dir.path(), r#""$@""#, &["--agent-cli", "--observe"]).ok()?;
            lacks(&out, &["PRIVATE"])?;
            let frame: Value = serde_json::from_str(&out)?;
            let peer =
                json!({"agent_id": "peer", "online": true, "source": "fixture", "stale": false});
            // The relays of whatever else runs on this machine are listed too.
            assert!(
                frame["agents"].as_array().unwrap().contains(&peer),
                "{frame}"
            );
            let source = json!({"source": "fixture", "kind": "mcp", "state": "ready"});
            assert!(frame["sources"].as_array().unwrap().contains(&source));
            // Asked for its own agents only, or two machines would ask each other forever.
            let asked = fs::read_to_string(dir.path().join("asked"))?;
            assert_eq!(asked.lines().count(), 1);
            has(&asked, &[r#""scope":"local""#])
        },
    ),
];
#[test]
fn front_door() {
    table(FRONT_DOOR);
}

const TOKEN: &str = "f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0";
/// What the Portal reads, and so all that a snapshot every MiOS AI account can read may hold.
const PUBLISHED: [(&str, &[&str]); 3] = [
    (
        "agents",
        &[
            "agent_id",
            "kind",
            "label",
            "online",
            "stale",
            "pending",
            "parent_agent_id",
            "node",
            "session_name",
            "source",
        ],
    ),
    (
        "subagents",
        &[
            "agent_id",
            "pane",
            "parent_pane",
            "agent_kind",
            "role",
            "session_name",
            "source",
        ],
    ),
    ("sources", &["kind", "source", "state"]),
];

/// One agent registered with a relay whose snapshots go to DIR/`to`. The person's own settings name a decoy.
fn registered(to: &str) -> Got<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    for made in ["snap", "decoy"] {
        fs::create_dir(at(made))?;
    }
    let native = repo().join("tools/lib/native.sh");
    let relay = format!("#!/bin/sh\nexec bash {native:?} mios-agent-relay \"$@\"\n");
    let relay = stand_in(dir.path(), "relay", &relay);
    write(
        &at("host.toml"),
        &format!("[portal.status]\nsnapshot_dir = {:?}\n", at(to)),
    );
    write(
        &at("user.toml"),
        &format!(
            "[portal.status]\nsnapshot_dir = {:?}\n[mcp.agents]\nbinary = {relay:?}\n[mcp.agents.observation]\nrefresh_s = 1\n\
             [mcp.federation]\nenabled = false\n[mcp.tmux]\nenabled = false\n",
            at("decoy")
        ),
    );
    let kind = setting(&["agent_cli", "tools"])[0]["name"].as_str();
    let probe = json!({"agent_id": "probe", "kind": kind, "label": "Probe", "token": TOKEN});
    let seen = session(
        server(dir.path(), TALK, &["--tmux-only"]),
        &[call("mios_agent_register", probe)],
    )?;
    assert_eq!(seen[0]["isError"], false, "{seen:?}");
    Ok(dir)
}
/// The names of the files in a folder.
fn held(folder: &Path) -> Vec<String> {
    let rows = fs::read_dir(folder).unwrap();
    rows.map(|row| row.unwrap().file_name().into_string().unwrap())
        .collect()
}
fn publish(dir: &Path, more: &[&str]) -> Run {
    let args = [&["--agent-cli", "--publish"], more].concat();
    server(dir, r#""$@""#, &args)
}

const SNAPSHOT: &[Case] = &[
    (
        "a snapshot belongs to its owner and holds only what the Portal reads",
        || {
            let dir = registered("snap")?;
            let dir = dir.path();
            // The whole overview does hold the owner's details, so their absence below means something.
            let private = [dir.to_str().unwrap(), "\"runtime_pid\"", "\"expires\""];
            let whole = server(dir, r#""$@""#, &["--agent-cli", "--observe"]).ok()?;
            has(&whole, &private)?;

            let uid = fs::metadata(dir)?.uid();
            let name = format!("agents-{uid}.json");
            let file = dir.join("snap").join(&name);
            let said: Value = serde_json::from_str(&publish(dir, &["--observe"]).ok()?)?;
            assert_eq!(said, json!({"published": file}));
            assert_eq!(held(&dir.join("snap")), [name], "no temporary file stays");
            assert!(
                held(&dir.join("decoy")).is_empty(),
                "the Portal reads no person's own setting"
            );
            let info = fs::metadata(&file)?;
            assert_eq!((info.mode() & 0o777, info.uid()), (0o640, uid));

            let text = fs::read_to_string(&file)?;
            lacks(&text, &private)?;
            let hash = run("sha256sum").input(TOKEN).ok()?;
            lacks(&text, &[TOKEN, &hash[..64]])?;
            let frame: Value = serde_json::from_str(&text)?;
            assert_eq!(frame["schema"], "mios.agents.observation.v1");
            let mut keys: Vec<_> = frame.as_object().unwrap().keys().collect();
            keys.sort();
            assert_eq!(keys, ["agents", "schema", "sources", "subagents", "ts"]);
            for (key, fields) in PUBLISHED {
                for row in frame[key].as_array().unwrap() {
                    let odd = row
                        .as_object()
                        .unwrap()
                        .keys()
                        .find(|f| !fields.contains(&f.as_str()));
                    assert_eq!(odd, None, "{key}");
                }
            }
            // The agents of whatever else runs on this machine may be there too.
            let agents = frame["agents"].as_array().unwrap();
            assert!(agents.iter().any(|row| row["agent_id"] == "probe"));
            assert!(
                agents.iter().all(|row| row["source"] == "local"),
                "{agents:?}"
            );
            // This relay, and the other machines of the workspace.
            for row in frame["sources"].as_array().unwrap() {
                assert!(
                    ["local", "workspace"].contains(&row["source"].as_str().unwrap()),
                    "{row}"
                );
            }
            Ok(())
        },
    ),
    (
        "a folder that cannot be written is named, and nothing stays behind",
        || {
            let dir = registered("snap/absent")?;
            let why = "cannot publish the observation frame";
            let refused = publish(dir.path(), &["--observe"]).done()?;
            assert_eq!(refused.code, 1);
            has(&refused.err, &[why])?;
            lacks(&refused.err, &["panicked"])?;
            assert!(held(&dir.path().join("snap")).is_empty());
            let odd = "--publish is valid only with --observe or --observe-stream";
            publish(dir.path(), &["--watch"]).refused(odd)?;
            Ok(())
        },
    ),
    (
        "the stream reports a missing folder once and publishes when it appears",
        || {
            let dir = registered("snap/late")?;
            let script = r#""$@" 2> errors & stream=$!
until_() { for ((n = 0; n < 300; n++)); do "$@" && return; sleep .1; done; echo "never: $*"; }
until_ grep -qs 'cannot publish' errors
sleep 2.5
kill -0 $stream || echo ended
mkdir snap/late
until_ test -e "snap/late/agents-$UID.json"
kill -TERM $stream; wait $stream; echo "code $? reported $(grep -c 'cannot publish the observation frame' errors)""#;
            let out = server(
                dir.path(),
                script,
                &["--agent-cli", "--publish", "--observe-stream"],
            )
            .dir(dir.path())
            .ok()?;
            assert_eq!(out, "code 0 reported 1\n");
            let late = dir.path().join("snap/late");
            let files = held(&late);
            assert_eq!(files.len(), 1, "{files:?}");
            assert_eq!(fs::metadata(late.join(&files[0]))?.mode() & 0o777, 0o640);
            has(
                &fs::read_to_string(late.join(&files[0]))?,
                &["mios.agents.observation.v1"],
            )
        },
    ),
];
#[test]
fn snapshot() {
    table(SNAPSHOT);
}
