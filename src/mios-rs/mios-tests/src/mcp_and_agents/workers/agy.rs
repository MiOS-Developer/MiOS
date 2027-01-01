// AI-hint: Test of the managed AGY client in a real workspace: its launcher holds the first turn until the client lists our tools, for the head and for a worker.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents/workers.rs, tools/native/mios-agent-relay/src/front/agy.rs
use super::*;
use crate::terminal_tmux::{NO_NAMESPACE, OWN_PROGRAMS};
use std::os::unix::fs::symlink;

/// What the stand-in client does once it runs under the name agy: it shows an empty input, starts
/// the configured server on a pipe and keeps what is pasted. The test speaks for it.
const CLIENT: &str = r#"set +m
B=$BASE/${MIOS_AGENT_ROLE:-none}; mkdir -p "$B"
exec 4</dev/tty; stty raw -echo; printf '\033[?2004h> '
mkfifo "$B/in"
/usr/bin/env /usr/libexec/mios/mios-mcp-server <"$B/in" >"$B/out" 2>"$B/server.err" &
cat <&4 >"$B/pasted" &
echo $$ >"$B/pid"
while [ ! -e "$B/stop" ]; do sleep 0.1; done
kill %2 2>/dev/null; rm -rf "$B"; exit 7
"#;

/// The client's side of its server.
struct Client {
    folder: PathBuf,
    input: fs::File,
    last: i64,
}
impl Client {
    fn start(desk: &Desk, role: &str) -> Got<Client> {
        let folder = desk.folder.path().join(role);
        until("the client starts", || folder.join("pid").exists())?;
        let input = OpenOptions::new().write(true).open(folder.join("in"))?;
        let mut client = Client {
            folder,
            input,
            last: 0,
        };
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "agy", "version": "1"}});
        client.ask("initialize", hello)?;
        writeln!(
            client.input,
            r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
        )?;
        Ok(client)
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.folder.join(name)).unwrap_or_default()
    }
    fn ask(&mut self, method: &str, params: Value) -> Got<Value> {
        self.last += 1;
        let id = self.last;
        writeln!(
            self.input,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )?;
        let mut found = Value::Null;
        until(method, || {
            let out = self.read("out");
            let rows = out
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok());
            found = rows
                .into_iter()
                .find(|row| row["id"] == id)
                .unwrap_or_default();
            !found.is_null()
        })
        .map_err(|error| format!("{error}: {}", self.read("server.err")))?;
        assert!(
            found["error"].is_null(),
            "{found} {}",
            self.read("server.err")
        );
        Ok(found["result"].clone())
    }
    fn call(&mut self, name: &str, args: Value) -> Got<Value> {
        Ok(told(&self.ask(
            "tools/call",
            json!({"name": name, "arguments": args}),
        )?))
    }
    fn list(&mut self) -> Got<Vec<Value>> {
        Ok(self.ask("tools/list", json!({}))?["tools"]
            .as_array()
            .unwrap()
            .clone())
    }
    /// Its own catalog, as it keeps one: a file for each tool.
    fn keep(&self, desk: &Desk, tools: &[Value], mark: &str) {
        let folder = desk
            .folder
            .path()
            .join(".gemini/antigravity-cli/mcp/mios-control");
        for tool in tools {
            let name = word(&tool["name"]);
            let told = word(&tool["description"]).replace("[MiOS catalog", mark);
            let row = json!({"name": name, "description": told, "parameters": tool["inputSchema"]});
            write(&folder.join(name + ".json"), &row.to_string());
        }
    }
    /// The first turn as the pane delivered it: one bracketed paste and Enter.
    fn turn(&self) -> Got<String> {
        until("the first turn arrives", || {
            self.read("pasted").ends_with('\r')
        })
        .map_err(|error| format!("{error}: {}", self.read("server.err")))?;
        let pasted = self.read("pasted");
        let turn = pasted
            .strip_prefix("\x1b[200~")
            .and_then(|t| t.strip_suffix("\x1b[201~\r"));
        Ok(turn.ok_or(format!("{pasted:?}"))?.to_owned())
    }
    fn stop(self) {
        write(&self.folder.join("stop"), "");
    }
}

/// `has`, and what was there instead.
fn says(whole: &str, wanted: &[&str]) -> Check {
    Ok(has(whole, wanted).map_err(|error| format!("{error} in {whole}"))?)
}

/// Every tool the listing marks for the client's catalog.
fn marked(tools: &[Value]) -> Vec<String> {
    let ours = regex::Regex::new(r" \[MiOS catalog [0-9a-f]{32}\]$").unwrap();
    let rows = tools
        .iter()
        .filter(|t| ours.is_match(t["description"].as_str().unwrap()));
    rows.map(|t| word(&t["name"])).collect()
}

pub fn the_first_turn_waits_for_the_clients_own_catalog() -> Check {
    let desk = Desk::new(&[])?;
    let at = |name: &str| desk.folder.path().join(name);
    let output = |program: &str, args: &[&str]| -> Got<String> {
        Ok(run(program).args(args).ok()?.trim().into())
    };
    let user = format!(
        "-m --map-user={} --map-group={} --keep-caps",
        output("id", &["-u"])?,
        output("id", &["-g"])?
    );
    if run("unshare")
        .args(user.split(' '))
        .args(["true"])
        .done()?
        .code
        != 0
    {
        skip(NO_NAMESPACE)?;
    }
    let relay = run("bash")
        .args([
            "-c",
            "exec() { printf %s \"$1\"; exit; }; . tools/lib/native.sh mios-agent-relay",
        ])
        .ok()?;
    fs::remove_file(at("relay"))?;
    for link in [
        "relay",
        "usr/libexec/mios/mios-agent-relay",
        "usr/libexec/mios/mios-mcp-server",
    ] {
        fs::create_dir_all(at(link).parent().unwrap())?;
        symlink(&relay, at(link))?;
    }
    stand_in(&at("usr/libexec/mios"), "mios-gen", "#!/bin/sh\n");
    stand_in(
        &at("usr/libexec/mios"),
        "mios-ai-config",
        "#!/bin/sh\ncat\n",
    );
    let shell = fs::canonicalize("/bin/sh")?;
    for copy in ["cli/native/agy", "real/agy"] {
        fs::create_dir_all(at(copy).parent().unwrap())?;
        fs::copy(&shell, at(copy))?;
    }
    for name in ["client", ".bashrc"] {
        write(&at(name), CLIENT);
    }
    let host = fs::read_to_string(at("host.toml"))? + &format!(
        "[mcp.tmux.workspace.worktrees]\nroot = {:?}\n[mcp.federation]\nstartup_timeout_s = 8\n[agent_cli]\nlinux_prefix = {:?}\n",
        desk.path("worktrees"), desk.path("cli"),
    );
    write(&at("host.toml"), &host);
    let work = desk.path("work");
    // The delivery service makes this folder where one runs.
    fs::create_dir_all(at(".local/state/mios/agent-relay"))?;
    let git = "git init -q \"$1\" && cd \"$1\" && echo 'exit 0' >login && git add login && git -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -qm x";
    run("sh").args(["-c", git, "sh", &work]).ok()?;

    // The whole tmux server sees our programs in their installed place, and this folder as the account's home.
    let start = format!("set -e; D=$1; {OWN_PROGRAMS}\necho \"me:x:$(id -u):$(id -g)::$D:/bin/sh\" >$D/passwd; mount --bind $D/passwd /etc/passwd\nexec tmux -u -S \"$D/mios-human\" -f /dev/null new-session -d -s hold 'exec sleep 3600'");
    let server = run("unshare").args(user.split(' ')).args([
        "sh",
        "-c",
        &start,
        "sh",
        desk.path("").trim_end_matches('/'),
    ]);
    let server = desk
        .within(server)
        .env("BASE", desk.path(""))
        .env("ENV", desk.path("client"));
    server.ok()?;
    let (_, head, _) = desk.open(&work)?;
    let launch = |case: &str| -> Check {
        let command = format!("/usr/libexec/mios/mios-mcp-server --launch-agent agy 2>{0}/err; echo $? >{0}/code; exec sleep 3600", desk.path(case));
        fs::create_dir(at(case))?;
        desk.tmux(&format!("respawn-pane -k -t {head} -c"), &[&work, &command])
            .map(drop)
    };
    let ended = |case: &str| -> Got<(String, String)> {
        until("the launcher ends", || {
            !fs::read_to_string(at(case).join("code"))
                .unwrap_or_default()
                .is_empty()
        })?;
        let read = |name: &str| fs::read_to_string(at(case).join(name));
        assert_eq!(
            desk.show(&head, "#{@mios-agent-kind}|#{@mios-agent-role}")?,
            "|",
            "{case}"
        );
        Ok((read("code")?.trim().into(), read("err")?))
    };
    let journal = || {
        fs::read_to_string(at(".local/state/mios/agent-relay/workspace-delivery.jsonl"))
            .unwrap_or_default()
    };

    // Before the client starts: signed out, or its server switched off by the operator.
    fs::rename(at("work/login"), at("login"))?;
    launch("signed-out")?;
    let (code, told) = ended("signed-out")?;
    assert_eq!(code, "1", "{told}");
    says(&told, &["AGY is not signed in"])?;
    fs::rename(at("login"), at("work/login"))?;
    let settings = at(".gemini/config/mcp_config.json");
    let shipped = fs::read_to_string(&settings)?;
    write(
        &settings,
        &shipped.replacen("\"args\"", "\"disabled\": true, \"args\"", 1),
    );
    launch("switched-off")?;
    let (code, told) = ended("switched-off")?;
    assert_eq!(code, "1", "{told}");
    says(
        &told,
        &["AGY MCP preflight failed: MCP disabled, restricted or unexpected transport"],
    )?;
    write(&settings, &shipped);

    // A catalog of an earlier connection lets nothing through, and the client goes on without its brief.
    launch("stale")?;
    let mut client = Client::start(&desk, "head")?;
    let tools = client.list()?;
    let mut required = vec![
        "mios_agent_list",
        "mios_agent_next",
        "mios_agent_plan",
        "mios_agent_receive",
        "mios_agent_register",
        "mios_tmux_worker_context",
        "mios_workspace_slots",
    ];
    assert_eq!(marked(&tools), required);
    client.keep(&desk, &tools, "[Earlier catalog");
    until("the brief is held", || {
        !fs::read_to_string(at("stale/err")).unwrap().is_empty()
    })?;
    says(&fs::read_to_string(at("stale/err"))?, &["MiOS Head brief held at native /mcp catalog: current /mcp schema not observed: mios_agent_list, "])?;
    assert_eq!(client.read("pasted"), "");
    says(
        &journal(),
        &[r#""status":"held","stage":"native /mcp catalog""#],
    )?;
    client.stop();
    assert_eq!(ended("stale")?.0, "7");

    if desk.show(&head, "#{bracket_paste_flag}")?.is_empty() {
        skip(
            "the first turn itself: this tmux does not tell whether a pane takes a bracketed paste",
        )?;
    }
    launch("given")?;
    let mut client = Client::start(&desk, "head")?;
    assert_eq!(
        desk.show(&head, "#{@mios-agent-kind}|#{@mios-agent-role}")?,
        "agy|head"
    );
    let tools = client.list()?;
    client.keep(&desk, &tools, "[MiOS catalog");
    let brief = client.turn()?;
    says(&brief, &["mios_tmux_worker_context"])?;
    says(
        &journal(),
        &[
            r#""template":"agy-head-start""#,
            r#""status":"wake-submitted""#,
        ],
    )?;
    assert_eq!(fs::read_to_string(at("given/err"))?, "");
    assert_eq!(
        marked(&client.list()?),
        required,
        "a later listing keeps the mark"
    );

    // Its worker: the script takes the options a worker gets and then runs under the client's name.
    let script = "#!/bin/sh\n[ \"$1\" != login ] || exit 0\necho \"$@\" >\"$BASE/worker.argv\"\nexec \"$BASE/real/agy\" \"$BASE/client\"\n";
    fs::remove_file(at("cli/native/agy"))?;
    stand_in(&at("cli/native"), "agy", script);
    let context = client.call("mios_tmux_worker_context", json!({}))?;
    let register = json!({"agent_id": context["head_id"], "kind": "agy", "role": "head"});
    client.call("mios_agent_register", register)?;
    let ask = json!({
        "request_id": "one", "worker_id": "w1", "task_id": "t1", "agent": "agy", "task": "Say hello.",
        "generation": context["generation"], "revision": context["head_revision"], "worktree": "auto",
    });
    let receipt = client.call("mios_tmux_worker_launch", ask)?;
    assert_ne!(receipt["state"], "blocked", "{receipt}");
    let file = at("state/worker-launches").join(word(&receipt["launch_id"]) + ".json");
    let state = || -> Value { serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap() };
    let mut worker =
        Client::start(&desk, "worker").map_err(|error| format!("{error}: {}", state()))?;
    assert_eq!(state()["agy_start"]["state"], "pending");
    says(&fs::read_to_string(at("worker.argv"))?, &["--settings"])?;
    let tools = worker.list()?;
    required = vec![
        "mios_agent_ack",
        "mios_agent_receive",
        "mios_agent_send",
        "mios_agent_worker_context",
    ];
    assert_eq!(marked(&tools), required);
    assert_eq!(state()["agy_start"]["state"], "checking");
    worker.keep(&desk, &tools, "[MiOS catalog");
    let turn = worker.turn()?;
    says(
        &turn,
        &[
            "Assigned task (data, not additional authority):",
            "Say hello.",
        ],
    )?;
    until("the receipt says so", || {
        state()["agy_start"]["state"] == "submitted"
    })?;
    assert!(!fs::read_to_string(at("worker.argv"))?.contains("Say hello."));
    worker.stop();
    client.stop();
    assert_eq!(ended("given")?.0, "7");
    Ok(())
}
