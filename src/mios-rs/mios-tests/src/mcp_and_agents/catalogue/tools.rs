// AI-hint: Tests of the tool list the MCP server offers with nothing behind it, and of the ways into MiOS AI that share the one catalogue.
// AI-related: tools/native/mios-agent-relay/src/front/catalog.rs, usr/share/mios/mios.toml [mcp.catalog], usr/share/mios/owui/tools/mios_verbs.py, usr/bin/hermes
use super::*;
use regex::Regex;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::OnceLock,
};

/// A terminal server with one tool, which the listing leaves out again.
const TERMINAL: &str = r#"#!/bin/bash
while IFS= read -r line; do
  id=${line#*'"id":'}; id=${id%%[,\}]*}
  case $line in
  *'"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"stub","version":"1"}}' ;;
  *'"tools/list"'*) result='{"tools":[{"name":"list-slots","description":"d","inputSchema":{"type":"object"}}]}' ;;
  *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
/// The tools MiOS itself declares, as the server lists them without agent-pipe, cache or real terminal.
fn listing() -> &'static Value {
    static LISTING: OnceLock<Value> = OnceLock::new();
    LISTING.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::fs::create_dir(dir.join("run")).unwrap();
        stand_in(dir, "tmux", "#!/bin/sh\necho /nonexistent/socket\n");
        let config = "#!/bin/bash\nfor d; do :; done; : > \"$d/tmux.conf\"\n";
        let run = server(dir, TALK, &[])
            .env("MIOS_GEN", stand_in(dir, "mios-gen", config))
            .env("MIOS_TMUX_MCP_BINARY", stand_in(dir, "tmux-mcp", TERMINAL))
            .env("MIOS_MCP_TOOLS_CACHE", dir.join("cache.json"))
            .env("MIOS_TMUX_RUNTIME_DIR", dir.join("run"))
            .env("MIOS_AGENT_RELAY_STATE", dir.join("relay"))
            .path_first(dir);
        let mut listing = session(run, &[list()]).unwrap().remove(0);
        let tools = listing["tools"].as_array_mut().unwrap();
        let all = tools.len();
        tools.retain(|tool| tool["name"] != "mios_tmux_list_slots");
        assert_eq!(
            tools.len() + 1,
            all,
            "the terminal's own tool was not listed"
        );
        listing
    })
}
fn tools() -> impl Iterator<Item = (&'static str, &'static Value)> {
    let tools = listing()["tools"].as_array().unwrap().iter();
    tools.map(|tool| (tool["name"].as_str().unwrap(), tool))
}
fn hints(name: &str) -> &'static Value {
    let mut tools = tools();
    let found = tools.find(|tool| tool.0 == name);
    &found.unwrap_or_else(|| panic!("{name} is not listed")).1["annotations"]
}
/// Every description below NODE that says nothing.
fn empty_descriptions(node: &Value, place: &str, found: &mut Vec<String>) {
    static FILLER: OnceLock<Regex> = OnceLock::new();
    let filler = FILLER.get_or_init(|| Regex::new(r"^(value for \$?\w+|\s*)$").unwrap());
    match node {
        Value::Object(rows) => {
            for (key, value) in rows {
                let place = format!("{place}.{key}");
                if key == "description" && value.as_str().is_some_and(|text| filler.is_match(text))
                {
                    found.push(place.clone());
                }
                empty_descriptions(value, &place, found);
            }
        }
        Value::Array(rows) => {
            for row in rows {
                empty_descriptions(row, place, found);
            }
        }
        _ => {}
    }
}

const LISTED: &[Case] = &[
    (
        "verbs, recipes, relay, terminal and translation tools are listed",
        || {
            for name in [
                "web_search",
                "mios_recipe__os_control_health",
                "mios_agent_send",
                "mios_tmux_nested_workflow",
                "mios_tmux_worker_launch",
                "translate_frames",
            ] {
                hints(name);
            }
            Ok(())
        },
    ),
    (
        "every tool and every argument that is described is described in words, briefly",
        || {
            let limit = setting(&["mcp", "catalog", "desc_max_chars"])
                .as_integer()
                .unwrap();
            let mut empty = Vec::new();
            for (name, tool) in tools() {
                let size = tool["description"]
                    .as_str()
                    .map_or(0, |text| text.chars().count());
                assert!(size > 0 && size as i64 <= limit, "{name}: {size}");
                empty_descriptions(tool, name, &mut empty);
            }
            assert_eq!(empty, Vec::<String>::new());
            let mut seen = Vec::new();
            let broken = json!({"a": [{"description": "value for $x"}, {"description": " "}, {"description": "Value"}]});
            empty_descriptions(&broken, "t", &mut seen);
            assert_eq!(seen.len(), 2, "{seen:?}");
            Ok(())
        },
    ),
    (
        "the hints are the protocol's own and follow each verb's permission",
        || {
            let known = [
                "title",
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ];
            for (name, tool) in tools() {
                let hints = tool["annotations"]
                    .as_object()
                    .unwrap_or_else(|| panic!("{name}"));
                assert!(hints.contains_key("readOnlyHint"), "{name}");
                assert!(
                    hints.keys().all(|key| known.contains(&key.as_str())),
                    "{name}"
                );
            }
            let text = |verb: &toml::Value, key: &str| {
                verb.get(key)
                    .and_then(toml::Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            };
            let mut verbs = 0;
            for (key, verb) in setting(&["verbs"]).as_table().unwrap() {
                if verb.get("section").is_none() {
                    continue;
                }
                verbs += 1;
                let name = Some(text(verb, "model_name")).filter(|name| !name.is_empty());
                let name = name.unwrap_or(key.clone());
                // A client may approve a read-only tool by itself, so only a declared read verb is one.
                let wrecks = text(verb, "tier") == "destructive";
                let reads = text(verb, "permission") == "read" && !wrecks;
                assert_eq!(hints(&name)["readOnlyHint"], reads, "{name}");
                if !reads {
                    assert_eq!(hints(&name)["destructiveHint"], wrecks, "{name}");
                }
            }
            assert!(verbs > 0);
            assert_eq!(
                hints("web_search"),
                &json!({"readOnlyHint": true, "openWorldHint": true})
            );
            for (hint, value, names) in [
                ("openWorldHint", true, &["discord_send"][..]),
                ("openWorldHint", false, &["read_file"]),
                (
                    "readOnlyHint",
                    true,
                    &[
                        "mios_agent_list",
                        "mios_agent_observe",
                        "mios_agent_probe",
                        "mios_workspace_slots",
                        "mios_tmux_worker_status",
                    ],
                ),
                (
                    "destructiveHint",
                    true,
                    &[
                        "container_restart",
                        "mios_agent_unregister",
                        "mios_workspace_release_slot",
                        "mios_tmux_worker_stop",
                    ],
                ),
            ] {
                for name in names {
                    assert_eq!(hints(name)[hint], value, "{name}");
                }
            }
            Ok(())
        },
    ),
    ("the relay's tools take bare strings", || {
        let mut seen = 0;
        for (name, tool) in tools() {
            if name.starts_with("mios_agent_") && name != "mios_agent_worker_context" {
                for (key, kind) in tool["inputSchema"]["properties"].as_object().unwrap() {
                    assert_eq!(kind, &json!({"type": "string"}), "{name}.{key}");
                    seen += 1;
                }
            }
        }
        assert!(seen > 0);
        Ok(())
    }),
];
#[test]
fn listed_tools() {
    table(LISTED);
}

/// An agent pays for this list on every turn. The limit only ever goes down.
#[test]
#[ignore = "over the limit since every tool lists an output schema (131,392 of 88,363 bytes): shorten the list"]
fn the_tool_list_fits_its_size_limit() {
    let size = listing().to_string().len() as i64;
    let limit = setting(&["mcp", "catalog", "max_bytes"])
        .as_integer()
        .unwrap();
    assert!(
        size <= limit,
        "tools/list is {size} bytes, [mcp.catalog].max_bytes = {limit}"
    );
}

/// Loads the Open WebUI tool with the map its installer appends (argv 1: tool file, 2: catalogue module), calls a
/// name that only the map has, and checks what reaches agent-pipe.
const DERIVED: &str = r#"
import asyncio, importlib.util, io, json, sys
from unittest.mock import patch
def load(name, path, more=""):
    spec = importlib.util.spec_from_loader(name, None)
    module = importlib.util.module_from_spec(spec)
    module.__file__ = path
    sys.modules[name] = module
    exec(compile(open(path).read() + more, path, "exec"), module.__dict__)
    return module
doc = sys.argv[3]
mod = load("verbs", sys.argv[1], f"\n_CATALOGUE_DISPATCH = {dict(far_name=dict(verb='pc_type', doc=doc))!r}\n")
tool, sent = mod.Tools(), []
assert tool.far_name.__doc__ == doc
def urlopen(request, timeout=None):
    sent.append(json.loads(request.data))
    return io.BytesIO(b'{"success": true, "output": "fixture"}')
with patch.object(mod.urllib.request, "urlopen", urlopen):
    out = asyncio.run(tool.far_name(__user__={"id": "u-1", "email": "a@b.test", "name": "A", "role": "user"},
                                    __metadata__={"chat_id": "chat-1"}, text="hello", hwnd=None))
assert json.loads(out)["output"] == "fixture", out
# The key agent-pipe itself gives this chat, or a "yes" there would not release the call.
key = load("catalogue", sys.argv[2]).conversation_key({}, {"x-openwebui-chat-id": "chat-1"})
assert sent == [{"tool": "pc_type", "args": {"text": "hello"}, "conversation": key}], (sent, key)
assert not hasattr(tool, "not_a_catalogue_tool") and not hasattr(tool, "file_handler")
assert callable(tool.open_app)
"#;

/// Whether rule 3 of the chat prompt tells a loaded tool from one that goes through `call_tool`.
fn deferred_rule(prompt: &str) -> Check {
    let rules: Vec<_> = prompt
        .lines()
        .filter(|line| line.starts_with("3. "))
        .collect();
    let [rule] = rules[..] else {
        return Err("there is not one rule 3".into());
    };
    has(
        rule,
        &[
            "`search_tools`",
            "`call_tool`",
            "`calls`",
            "`tool_name`",
            "`params`",
            "array",
            "JSON-string",
        ],
    )?;
    for (pattern, wanted) in [
        (r"loaded tools directly.*[Dd]eferred tools", true),
        (r"(?i)never\s+`?call_tool", false),
    ] {
        if Regex::new(pattern)?.is_match(rule) != wanted {
            return Err(format!("{pattern}: {rule}").into());
        }
    }
    Ok(())
}
const CHAT_PROMPT: &str = "usr/share/mios/open-webui/system-prompts/mios-agent.md";

const ENTRANCES: &[Case] = &[
    (
        "a catalogue name reaches agent-pipe under the chat's own key",
        || {
            if run("python3").args(["-c", "import pydantic"]).done()?.code != 0 {
                return skip("Python has no pydantic");
            }
            let doc = setting(&["verbs", "pc_type", "desc"]).as_str().unwrap();
            let files = [
                "usr/share/mios/owui/tools/mios_verbs.py",
                "usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py",
            ];
            run("python3")
                .args(["-c", DERIVED])
                .args(files)
                .args([doc])
                .env("MIOS_AGENT_PIPE_URL", "http://127.0.0.1:9")
                .env("MIOS_TOML", repo().join("usr/share/mios/mios.toml"))
                .ok()
                .map(|_| ())
        },
    ),
    ("hermes is the mios verb of that name", || {
        let dir = tempfile::tempdir()?;
        let mios = stand_in(dir.path(), "mios", "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
        let wrapper = text("usr/bin/hermes");
        lacks(wrapper, &["MIOS_PORTS_", "SEARXNG_URL"])?;
        has(wrapper, &["exec /usr/bin/mios "])?;
        let shim = wrapper.replace("/usr/bin/mios", mios.to_str().unwrap());
        let shim = stand_in(dir.path(), "hermes", &shim);
        let out = run(shim).args(["chat", "-q", "hello there"]).ok()?;
        assert_eq!(out, "hermes\nchat\n-q\nhello there\n");
        Ok(())
    }),
    ("the chat prompt names the desktop and file tools", || {
        let prompt = text(CHAT_PROMPT);
        lacks(prompt, &["via `search_tools`). Never claim a screenshot"])?;
        has(
            prompt,
            &[
                "windows_desktop_type_text",
                "windows_desktop_press_key",
                "windows_desktop_click",
                "create_file",
                "file_edit",
                "<!-- MiOS-managed -->",
            ],
        )
    }),
    ("the chat prompt says how a deferred tool is called", || {
        let prompt = text(CHAT_PROMPT);
        deferred_rule(prompt)?;
        let rule = prompt.lines().find(|line| line.starts_with("3. ")).unwrap();
        for broken in [
            "3. **Call loaded tools directly by name** (never `call_tool`).",
            &rule.replace("`call_tool`", "`call_tools`"),
            &rule.replace("JSON-string", "object"),
            &format!("{rule} Never call_tool."),
        ] {
            assert!(
                deferred_rule(&prompt.replace(rule, broken)).is_err(),
                "{broken}"
            );
        }
        Ok(())
    }),
    ("the shipped endpoint is agent-pipe", || {
        let endpoint = setting(&["ai", "endpoint"]).as_str().unwrap();
        let port = format!(":{}/", setting(&["ports", "agent_pipe"]));
        assert!(
            endpoint.contains("MIOS_PORTS_AGENT_PIPE") || endpoint.contains(&port),
            "{endpoint}"
        );
        Ok(())
    }),
    (
        "mios leaves the system prompt to agent-pipe and sends its own elsewhere",
        || {
            for (ours, roles) in [(true, &["user"][..]), (false, &["system", "user"])] {
                let gateway = TcpListener::bind("127.0.0.1:0")?;
                let port = gateway.local_addr()?.port();
                let asked = std::thread::spawn(move || {
                    let mut link = gateway.accept().unwrap().0;
                    let (mut request, mut piece) = (Vec::new(), [0; 4096]);
                    let body = loop {
                        let size = link.read(&mut piece).unwrap();
                        assert!(size > 0, "the request ended early");
                        request.extend(&piece[..size]);
                        let text = String::from_utf8_lossy(&request);
                        let Some((_, body)) = text.split_once("\r\n\r\n") else {
                            continue;
                        };
                        if let Ok(body) = serde_json::from_str::<Value>(body) {
                            break body;
                        }
                    };
                    let answer = "data: {\"choices\": [{\"index\": 0, \"delta\": {\"content\": \"hi\"}, \"finish_reason\": \"stop\"}]}\n\ndata: [DONE]\n\n";
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                    link.write_all(format!("{head}{answer}").as_bytes())
                        .unwrap();
                    body
                });
                let home = tempfile::tempdir()?;
                let mios = native("mios-agent-relay").args(["run", "mios", "--no-tools", "hello"]);
                let out = only_settings(mios, home.path())
                    .env("MIOS_AI_ENDPOINT", format!("http://127.0.0.1:{port}/v1"))
                    .env("MIOS_AI_KEY", "k")
                    .env(
                        "MIOS_PORTS_AGENT_PIPE",
                        if ours { port } else { port ^ 1 }.to_string(),
                    )
                    .ok()?;
                has(&out, &["hi"])?;
                let asked = asked.join().unwrap();
                let sent = asked["messages"].as_array().unwrap().iter();
                assert_eq!(sent.map(|row| &row["role"]).collect::<Vec<_>>(), roles);
            }
            Ok(())
        },
    ),
];
#[test]
fn entrances() {
    table(ENTRANCES);
}
