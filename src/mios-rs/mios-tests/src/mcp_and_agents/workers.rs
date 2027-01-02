// AI-hint: Tests of the agent workspace: workers, wake-ups, peers and supervision, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents.rs, src/mios-rs/mios-tests/src/support.rs, tools/native/mios-agent-relay/src/main.rs, tools/native/mios-agent-relay/src/front/bridge.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions, Permissions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime},
};

mod agy;

type Got<T> = Result<T, Box<dyn std::error::Error>>;

fn until(what: &str, mut seen: impl FnMut() -> bool) -> Check {
    let end = Instant::now() + Duration::from_secs(20);
    while !seen() {
        if Instant::now() > end {
            return Err(format!("never happened: {what}").into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn word(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("no text: {value}"))
        .into()
}

/// A folder that only its owner can open, which the programs insist on.
fn private() -> tempfile::TempDir {
    let mut folder = tempfile::Builder::new();
    let owner = Permissions::from_mode(0o700);
    let folder = folder.prefix("mw-").permissions(owner);
    folder.tempdir_in("/tmp").unwrap()
}

fn start_time(pid: &str) -> i64 {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = stat.rsplit_once(") ").unwrap().1;
    rest.split(' ').nth(19).unwrap().parse().unwrap()
}

/// A private terminal server and the settings every program on it reads: the shipped ones, then `host`.
struct Desk {
    folder: tempfile::TempDir,
    config: Value,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = self.tmux("kill-server", &[]);
    }
}

impl Desk {
    fn new(host: &[(&str, Value)]) -> Got<Desk> {
        if !installed("tmux") {
            skip("no tmux")?;
        }
        let folder = private();
        let mut config = serde_json::to_value(workspace_policy()).unwrap();
        let relay = folder.path().join("relay");
        let mut layer = format!(
            "[mcp.agents]\nbinary = {:?}\n[mcp.tmux.workspace]\n",
            relay.display().to_string()
        );
        for (key, value) in host {
            layer += &format!("{key} = {value}\n");
            config[key] = value.clone();
        }
        // The head's brief of this checkout: the machine may have none installed.
        let brief = repo().join("usr/share/mios/ai/head-orchestrator.md");
        let brief = brief.canonicalize().unwrap().display().to_string();
        layer += &format!("[mcp.tmux.workspace.head]\nprompt_file = {brief:?}\n");
        write(&folder.path().join("host.toml"), &layer);
        let native = repo().canonicalize().unwrap().join("tools/lib/native.sh");
        let run = format!(
            "#!/bin/sh\nexec bash {} mios-agent-relay \"$@\"\n",
            native.display()
        );
        stand_in(folder.path(), "relay", &run);
        // The resource pane's program; without it the pane would end at once.
        stand_in(folder.path(), "btop", "#!/bin/sh\nexec sleep 3600\n");
        let theme = "#!/bin/sh\nfor d; do :; done\n: > \"$d/tmux.conf\"\n";
        stand_in(folder.path(), "mios-gen", theme);
        for name in ["run", "state"] {
            fs::create_dir(folder.path().join(name)).unwrap();
            fs::set_permissions(folder.path().join(name), Permissions::from_mode(0o700)).unwrap();
        }
        Ok(Desk { folder, config })
    }

    fn path(&self, name: &str) -> String {
        self.folder.path().join(name).display().to_string()
    }

    /// Under a plain C locale, which must not break a workspace.
    fn environment(&self) -> Vec<(&'static str, String)> {
        let path = std::env::var("PATH").unwrap();
        let shipped = repo().join("usr/share/mios/mios.toml");
        vec![
            ("PATH", format!("{}:{path}", self.path(""))),
            ("LC_ALL", "C".into()),
            ("HOME", self.path("")),
            ("XDG_RUNTIME_DIR", self.path("run")),
            ("MIOS_TMUX_RUNTIME_DIR", self.path("run")),
            ("MIOS_AGENT_RELAY_STATE", self.path("state")),
            (
                "MIOS_VENDOR_TOML",
                shipped.canonicalize().unwrap().display().to_string(),
            ),
            ("MIOS_HOST_TOML", self.path("host.toml")),
            ("MIOS_HOST_TOML_D", self.path("none.d")),
            ("MIOS_USER_TOML", self.path("none.toml")),
            ("MIOS_USER_TOML_D", self.path("none.d")),
            ("MIOS_GEN", self.path("mios-gen")),
            ("MIOS_TMUX_MCP_BINARY", self.path("tmux-mcp")),
            ("MIOS_AI_ENDPOINT", "http://127.0.0.1:1/v1".into()),
            ("MIOS_AI_MODEL", "m".into()),
        ]
    }

    fn within(&self, run: Run) -> Run {
        let set = |run: Run, (name, value): (&str, String)| run.env(name, value);
        self.environment().into_iter().fold(run, set).limit(30)
    }

    /// `line` split at spaces, then `rest` as it is.
    fn tmux(&self, line: &str, rest: &[&str]) -> Got<String> {
        let socket = self.path("mios-human");
        let run = run("tmux").args(["-u", "-S", &socket, "-f", "/dev/null"]);
        let run = run.args(line.split(' ')).args(rest);
        let out = self.within(run).ok();
        Ok(out.map_err(|e| format!("tmux {line}: {e}"))?.trim().into())
    }
    fn show(&self, pane: &str, format: &str) -> Got<String> {
        self.tmux(&format!("display-message -p -t {pane}"), &[format])
    }
    fn mark(&self, pane: &str, marks: &[(&str, &str)]) -> Check {
        for (name, value) in marks {
            self.tmux(&format!("set-option -p -t {pane} {name}"), &[value])?;
        }
        Ok(())
    }
    fn panes(&self, target: &str, format: &str) -> Got<Vec<String>> {
        let rows = self.tmux(&format!("list-panes {target} -F"), &[format])?;
        Ok(rows.lines().map(str::to_owned).collect())
    }

    /// One workspace request, as the launcher sends it.
    fn workspace(&self, action: &str, more: Value) -> Got<Value> {
        let native = self.path("relay");
        let mut request = json!({
            "action": action, "adapter": format!("{native} run mios-mcp-server"),
            "adapter_python": setting(&["mcp", "python"]).as_str(), "workspace": self.config,
            "human_socket": "mios-human", "socket": self.path("mios-human"), "session": "work",
            "directory": self.path(""), "observer_command": "sleep 3600",
        });
        for (key, value) in more.as_object().unwrap() {
            request[key] = value.clone();
        }
        let run = self.within(run(native)).args(["--workspace"]);
        let done = run.input(&request.to_string()).done()?;
        let answer: Value =
            serde_json::from_str(&done.out).map_err(|e| format!("{e}: {}", done.err))?;
        if done.code != 0 || answer["ok"] != true {
            return Err(answer["error"].to_string().into());
        }
        Ok(answer["result"].clone())
    }

    /// Opens a workspace on a large desktop: the answer, its head and its observer.
    fn open(&self, directory: &str) -> Got<(Value, String, String)> {
        self.tmux("new-session -d -s base -x 200 -y 60", &["sleep 3600"])?;
        let latch = format!("mios-latch-{}", std::process::id());
        let more = json!({"directory": directory, "latch": latch, "command": "sleep 3600"});
        let opened = self.workspace("open", more)?;
        let head = word(&opened["head"]);
        self.tmux(&format!("resize-window -t {head} -x 200 -y 60"), &[])?;
        let sized = self.fit(&head)?;
        let observer = word(&sized["observer"]);
        Ok((opened, head, observer))
    }
    fn fit(&self, head: &str) -> Got<Value> {
        let sized = self.workspace("resize", json!({ "head": head }))?;
        assert_eq!(
            (&sized["managed"], &sized["layout"]),
            (&json!(true), &json!("desktop"))
        );
        Ok(sized)
    }

    /// Left, top, width and height of every pane beside this one, without its title line.
    fn cells(&self, pane: &str) -> Got<HashMap<String, [i64; 4]>> {
        // tmux 3.8 prints its layouts as JSON, so ask for the numbers.
        let ask = "#{pane_id} #{pane_left} #{pane_top} #{pane_width} #{pane_height}";
        let rows = self.panes(&format!("-t {pane}"), ask)?;
        let read = rows.iter().map(|row| {
            let (id, place) = row.split_once(' ').unwrap();
            let place: Vec<i64> = place.split(' ').map(|n| n.parse().unwrap()).collect();
            (id.to_owned(), place.try_into().unwrap())
        });
        Ok(read.collect())
    }

    /// A worker as a launcher leaves it: its marks, in whatever place the split gave it.
    fn worker(&self, head: &str, slot: &str, owner: &str) -> Got<String> {
        let split = format!("split-window -d -v -P -F #{{pane_id}} -t {head}");
        let pane = self.tmux(&split, &["sleep 3600"])?;
        self.mark(
            &pane,
            &[
                ("@mios-workspace-worker", head),
                ("@mios-workspace-slot", slot),
                ("@mios-workspace-dynamic", "1"),
                ("@mios-mcp-owner", owner),
            ],
        )?;
        self.tmux(&format!("select-layout -t {head} tiled"), &[])?;
        Ok(pane)
    }

    fn server(&self, head: &str) -> Got<Server> {
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            _ => "amd64",
        };
        let unpack = "tar xOf usr/share/mios/vendored/bin.tar tmux-mcp/tmux-mcp_linux_$1.tar.gz | tar xz -C \"$2\" tmux-mcp";
        run("sh")
            .args(["-c", unpack, "sh", arch, &self.path("")])
            .ok()?;
        let socket = self.path("mios-human");
        let mut command = Command::new(self.path("relay"));
        command.args(["run", "mios-mcp-server"]).env_clear();
        command.envs(self.environment());
        if let Some(built) = std::env::var_os("MIOS_NATIVE_BIN_DIR") {
            command.env("MIOS_NATIVE_BIN_DIR", built);
        }
        let pid = self.show(head, "#{pid}")?;
        command
            .env("MIOS_TMUX_UI_SOCKET", &socket)
            .env("MIOS_TMUX_UI_PANE", head);
        command
            .env("TMUX", format!("{socket},{pid},0"))
            .env("TMUX_PANE", head);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn()?;
        let (tell, answers) = mpsc::channel();
        let out = BufReader::new(child.stdout.take().unwrap());
        thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                let _ = tell.send(line);
            }
        });
        let input = child.stdin.take();
        let mut server = Server {
            child,
            input,
            answers,
            last: 0,
        };
        let hello = json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"}});
        server.ask(vec![("initialize", hello)])?;
        server.send(json!({"method": "notifications/initialized"}))?;
        Ok(server)
    }
}

/// The MCP server of one head, on its input and output.
struct Server {
    child: Child,
    input: Option<ChildStdin>,
    answers: mpsc::Receiver<String>,
    last: i64,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.input = None;
        let mut ended = || matches!(self.child.try_wait(), Ok(Some(_)));
        if until("the server ends with its input", &mut ended).is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Server {
    fn send(&mut self, mut message: Value) -> Check {
        message["jsonrpc"] = "2.0".into();
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{message}")?;
        Ok(input.flush()?)
    }
    /// Sends every request before it reads the first answer; the results are in the order of the requests.
    fn ask(&mut self, requests: Vec<(&str, Value)>) -> Got<Vec<Value>> {
        let first = self.last + 1;
        for (method, params) in requests {
            self.last += 1;
            self.send(json!({"id": self.last, "method": method, "params": params}))?;
        }
        let mut found = HashMap::new();
        while found.len() as i64 <= self.last - first {
            let line = self.answers.recv_timeout(Duration::from_secs(60))?;
            let answer: Value = serde_json::from_str(&line)?;
            if let Some(id) = answer["id"]
                .as_i64()
                .filter(|_| answer.get("method").is_none())
            {
                found.insert(id, answer["result"].clone());
            }
        }
        Ok((first..=self.last)
            .map(|id| found.remove(&id).unwrap())
            .collect())
    }
    fn calls(&mut self, calls: &[(&str, Value)]) -> Got<Vec<Value>> {
        let request =
            |(name, args): &(&str, Value)| ("tools/call", json!({"name": name, "arguments": args}));
        let results = self.ask(calls.iter().map(request).collect())?;
        match results.iter().find(|result| result["isError"] == true) {
            Some(result) => Err(result.to_string().into()),
            None => Ok(results),
        }
    }
    fn call(&mut self, name: &str, args: Value) -> Got<Value> {
        Ok(self.calls(&[(name, args)])?.remove(0))
    }
    /// The slot, pane, `dynamic` and `parked` of every worker this server lists.
    fn slots(&mut self) -> Got<Vec<(i64, String, Value, Value)>> {
        let answer = self.call("mios_workspace_slots", json!({}))?;
        let rows = answer["structuredContent"]["slots"]
            .as_array()
            .unwrap()
            .clone();
        let row = |row: &Value| {
            (
                row["slot"].as_i64().unwrap(),
                word(&row["paneId"]),
                row["dynamic"].clone(),
                row["parked"].clone(),
            )
        };
        Ok(rows.iter().map(row).collect())
    }
    fn numbers(&mut self) -> Got<Vec<i64>> {
        Ok(self.slots()?.into_iter().map(|row| row.0).collect())
    }
}

/// The text of a result, which is JSON.
fn told(result: &Value) -> Value {
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn workers_fill_the_column_under_the_observer() -> Check {
    let desk = Desk::new(&[("empty_spawn_cell", json!(false))])?;
    let directory = desk.path("dir#{session_name}");
    fs::create_dir(&directory)?;
    let (opened, head, observer) = desk.open(&directory)?;
    assert_eq!(opened["worker_panes"], 0);
    assert_eq!(desk.show(&head, "#{pane_current_path}")?, directory);
    assert_eq!(
        desk.panes("-a", "#{@mios-workspace-worker}")?.concat(),
        "",
        "no worker yet"
    );
    let starts = desk.panes("-a", "#{pane_start_command}|#{@mios-workspace-anchor-for}")?;
    let idle: Vec<_> = starts
        .iter()
        .filter(|row| row.contains("sleep infinity"))
        .collect();
    assert_eq!(idle.len(), 1, "{starts:?}");
    assert!(
        idle[0].ends_with(&format!("|{head}")),
        "only the storage waits"
    );
    let alone = || -> Check {
        let cells = desk.cells(&head)?;
        assert_eq!((cells.len(), cells[&observer][3]), (3, 59));
        Ok(())
    };
    alone()?;

    let mut workers = Vec::new();
    for slot in ["1", "2", "3", "4"] {
        workers.push(desk.worker(&head, slot, &format!("agent-{slot}"))?);
        assert_eq!(desk.fit(&head)?["workers"], json!(workers));
        let cells = desk.cells(&head)?;
        let ([_, _, width, _], [left, top, _, height]) = (cells[&head], cells[&observer]);
        // Its title is on line 0.
        assert_eq!((left, top), (width + 1, 1));
        assert!(height < 20, "the observer makes room: {height}");
        for worker in &workers {
            let [x, y, ..] = cells[worker];
            assert!(
                x > width && y > height,
                "{worker} is not under the observer"
            );
        }
    }
    let kill = |pane: &String| desk.tmux(&format!("kill-pane -t {pane}"), &[]);
    kill(&workers.remove(1))?;
    assert_eq!(desk.fit(&head)?["workers"], json!(workers));
    assert_eq!(desk.show(&workers[0], "#{@mios-mcp-owner}")?, "agent-1");
    workers.iter().try_for_each(|pane| kill(pane).map(drop))?;
    assert_eq!(desk.fit(&head)?["workers"], json!([]));
    alone()?;

    let resource = || desk.show(&head, "#{@mios-workspace-resource}");
    let lost = resource()?;
    for (row, again) in [("shipped", false), ("replaced", true)] {
        let pane = resource()?;
        assert_eq!(pane != lost, again, "{row}");
        assert_eq!(
            desk.show(&pane, "#{@mios-workspace-resource-for}")?,
            head,
            "{row}"
        );
        kill(&pane)?;
        desk.fit(&head)?;
    }
    alone()
}

fn one_empty_cell_waits_to_be_claimed() -> Check {
    let desk = Desk::new(&[])?;
    let (opened, head, observer) = desk.open("/tmp")?;
    assert_eq!(opened["worker_panes"], 1);
    let here =
        |pane: &str| Ok::<bool, Box<dyn std::error::Error>>(desk.cells(&head)?.contains_key(pane));
    let workers = desk.fit(&head)?["workers"].clone();
    let cell = word(&workers[0]);
    assert_eq!(workers, json!([cell]));
    assert_eq!(desk.cells(&head)?.len(), 4);
    let label = setting(&["mcp", "tmux", "workspace", "empty_spawn_cell_label"])
        .as_str()
        .unwrap();
    assert_eq!(
        desk.show(&cell, "#{@mios-workspace-worker} #{pane_title}")?,
        format!("{head} {label}")
    );
    let waiting = "#{@mios-workspace-slot} #{==:#{@mios-workspace-reserved},#{pane_pid}}";
    assert_eq!(desk.show(&cell, waiting)?, "1 1");

    // A worker takes its place; the cell comes back when the worker is gone.
    let worker = desk.worker(&head, "2", "agent")?;
    desk.fit(&head)?;
    assert!(here(&worker)? && !here(&cell)?);
    desk.tmux(&format!("kill-pane -t {worker}"), &[])?;
    desk.fit(&head)?;
    assert!(here(&cell)? && here(&observer)?);

    let claim = |owner: &str| {
        desk.workspace(
            "claim",
            json!({"head": head, "slot": 1, "owner": owner, "command": "sleep 3600"}),
        )
    };
    let release = |owner: &str| {
        desk.workspace(
            "release",
            json!({"head": head, "slot": 1, "owner": owner, "pane": cell}),
        )
    };
    let held = json!({"managed": true, "pane": cell});
    assert_eq!(claim("first")?, held);
    assert_eq!(desk.show(&cell, waiting)?, "1 0");
    assert_eq!(claim("second")?, json!({"managed": false}));
    has(
        &release("second").unwrap_err().to_string(),
        &["ownership changed"],
    )?;
    assert_eq!(release("first")?, held);
    assert_eq!(desk.show(&cell, waiting)?, "1 1");
    desk.fit(&head)?;
    Ok(())
}

fn a_server_lists_only_the_workers_it_opened() -> Check {
    let desk = Desk::new(&[])?;
    let (_, head, observer) = desk.open("/tmp")?;
    let mut server = desk.server(&head)?;
    for slot in 1..=3 {
        let opened = server.call("mios_tmux_open_pane", json!({ "slot": slot }))?;
        assert_eq!(opened["structuredContent"]["slot"], slot);
    }
    let rows = server.slots()?;
    // The first worker moved into the waiting cell, the others got panes of their own.
    let dynamic: Vec<_> = rows.iter().map(|row| (row.0, row.2.clone())).collect();
    assert_eq!(
        dynamic,
        [(1, json!(false)), (2, json!(true)), (3, json!(true))]
    );
    for row in &rows[1..] {
        assert_eq!(desk.show(&row.1, "#{@mios-workspace-dynamic}")?, "1");
    }
    assert!(desk.cells(&head)?[&observer][3] < 20);
    for (slot, left) in [(json!(1), vec![2, 3]), (json!(3), vec![2])] {
        server.call("mios_workspace_release_slot", json!({ "slot": slot }))?;
        assert_eq!(server.numbers()?, left);
    }

    // A list has no structured content: the protocol allows only an object there.
    let pane = rows[1].1.clone();
    let listed = server.call("mios_tmux_list_slots", json!({}))?;
    assert!(listed.get("structuredContent").is_none());
    assert_eq!(
        told(&listed),
        json!([{"slot": 2, "paneId": pane, "isolated": false, "origin": "created", "isAlive": true}])
    );
    for (name, wrong) in [
        ("@mios-workspace-worker", "%8"),
        ("@mios-workspace-slot", "9"),
        ("@mios-mcp-owner", "other"),
    ] {
        let right = desk.show(&pane, &format!("#{{{name}}}"))?;
        for (value, seen) in [(wrong, vec![]), (&right, vec![2])] {
            desk.mark(&pane, &[(name, value)])?;
            assert_eq!(server.numbers()?, seen, "{name} {value}");
        }
    }
    // Another server of the same head has no record of it, whatever the marks say.
    assert!(desk.server(&head)?.numbers()?.is_empty());

    // A dead pane, then another process in that pane.
    desk.tmux(&format!("set-option -p -t {pane} remain-on-exit on"), &[])?;
    let pid = desk.show(&pane, "#{pane_pid}")?;
    run("kill").args(["-KILL", &pid]).ok()?;
    // tmux before 3.8 goes on naming the process.
    until("the pane is dead", || {
        desk.show(&pane, "#{pane_dead}")
            .is_ok_and(|seen| seen == "1")
    })?;
    assert!(server.numbers()?.is_empty());
    desk.tmux(&format!("respawn-pane -k -t {pane}"), &["sleep 3600"])?;
    assert!(server.numbers()?.is_empty());
    desk.tmux(&format!("kill-pane -t {pane}"), &[])?;

    for slot in [4, 5] {
        server.call("mios_tmux_open_pane", json!({ "slot": slot }))?;
    }
    server.call("mios_workspace_release_slot", json!({"slot": "all"}))?;
    assert!(server.numbers()?.is_empty());
    until("only the waiting cell is left", || {
        desk.cells(&head).is_ok_and(|cells| cells.len() == 4)
    })
}

fn a_parked_fleet_worker_needs_its_storage_and_its_receipt() -> Check {
    let desk = Desk::new(&[])?;
    let (_, head, _) = desk.open("/tmp")?;
    desk.mark(&head, &[("@mios-agent-role", "head")])?;
    let context = desk.workspace("launch-context", json!({ "head": head }))?;
    let mut server = desk.server(&head)?;
    let (launch, storage) = ("a".repeat(64), format!("mios-workspace-{}", &head[1..]));
    let new = format!("new-window -d -t ={storage}: -P -F #{{pane_id}}");
    let pane = desk.tmux(&new, &["sh -c 'sleep 3600 & wait'"])?;
    let marks = [
        ("@mios-workspace-worker", &head[..]),
        ("@mios-workspace-storage-for", &head),
        ("@mios-worker-launch-id", &launch),
        ("@mios-mcp-owner", &launch),
        ("@mios-workspace-slot", "3"),
    ];
    desk.mark(&pane, &marks)?;
    let pid = desk.show(&pane, "#{pane_pid}")?;
    let children = format!("/proc/{pid}/task/{pid}/children");
    let child = || fs::read_to_string(&children).unwrap().trim().to_owned();
    until("the worker started its client", || !child().is_empty())?;
    let receipt = json!({
        "launch_id": launch, "generation": context["generation"], "state": "cli_started", "pane": pane,
        "head_pane": head, "socket": desk.path("mios-human"), "session": "work",
        "window": desk.show(&head, "#{window_id}")?, "bootstrap_pid": pid.parse::<i64>()?,
        "bootstrap_start": start_time(&pid), "cli_pid": child().parse::<i64>()?,
        "agent": "tool", "task_id": "task", "worker_id": "worker",
    });
    let ledger = desk.folder.path().join("state/worker-launches");
    fs::create_dir_all(&ledger)?;
    fs::set_permissions(&ledger, Permissions::from_mode(0o700))?;
    let record = |key: &str, value: Value| {
        let mut receipt = receipt.clone();
        receipt[key] = value;
        let path = ledger.join(format!("{launch}.json"));
        write(&path, &receipt.to_string());
        fs::set_permissions(path, Permissions::from_mode(0o600)).unwrap();
    };
    let mut listed = |row: &str, wanted: bool| -> Check {
        let rows: Vec<_> = server
            .slots()?
            .into_iter()
            .map(|r| (r.0, r.1, r.3))
            .collect();
        let good = vec![(3, pane.clone(), json!(true))];
        assert_eq!(rows, if wanted { good } else { vec![] }, "{row}");
        Ok(())
    };
    listed("no receipt", false)?;
    for (key, value) in [
        ("generation", json!("old")),
        ("state", json!("exited")),
        ("cli_pid", json!(1)),
    ] {
        record("task_id", json!("task"));
        listed("a good receipt", true)?;
        record(key, value);
        listed(key, false)?;
    }
    record("task_id", json!("task"));
    for (name, right) in &marks[..3] {
        desk.mark(&pane, &[(name, "%999")])?;
        listed(name, false)?;
        desk.mark(&pane, &[(name, right)])?;
        listed(name, true)?;
    }
    let split = format!("split-window -d -t {pane} -P -F #{{pane_id}}");
    let extra = desk.tmux(&split, &["sleep 3600"])?;
    listed("a second pane in its window", false)?;
    desk.tmux(&format!("kill-pane -t {extra}"), &[])?;
    listed("alone again", true)?;
    desk.tmux(
        &format!("rename-session -t ={storage} mios-workspace-999"),
        &[],
    )?;
    listed("not this head's storage", false)
}

fn twelve_workers_run_at_once_most_of_them_out_of_view() -> Check {
    let desk = Desk::new(&[("visible_workers", json!(4))])?;
    let (_, head, _) = desk.open("/tmp")?;
    let mut server = desk.server(&head)?;
    for slot in 1..=12 {
        let opened = server.call("mios_tmux_open_pane", json!({ "slot": slot }))?;
        assert_eq!(told(&opened)["slot"], slot);
        if slot == 5 {
            let stored = format!("mios-workspace-{}", &head[1..]);
            let seen = "#{@mios-workspace-worker} #{@mios-workspace-storage-for} #{?@mios-mcp-owner,used,empty}";
            let workers = desk.panes(&format!("-s -t ={stored}"), seen)?;
            assert!(
                workers.contains(&format!("{head} {head} used")),
                "one worker is stored: {workers:?}"
            );
        }
    }
    let rows = told(&server.call("mios_tmux_list_slots", json!({}))?);
    let mut held: Vec<_> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| word(&r["paneId"]))
        .collect();
    let calls: Vec<_> = (1..=12)
        .map(|slot| {
            let command = format!("echo RECEIPT={slot} PID=$$ PANE=$TMUX_PANE");
            let args = json!({"slot": slot, "timeoutSeconds": 15, "command": command});
            ("mios_tmux_execute_command", args)
        })
        .collect();
    for ((slot, pane), done) in (1..).zip(&held).zip(server.calls(&calls)?) {
        let done = told(&done);
        assert_eq!(done["exitCode"], 0, "{slot}: {done}");
        let output = word(&done["output"]);
        let ends = format!("PANE={pane}");
        assert!(
            output.contains(&format!("RECEIPT={slot} PID=")) && output.contains(&ends),
            "{output}"
        );
    }
    held.sort();
    held.dedup();
    assert_eq!(held.len(), 12);

    let last = |more: Value| {
        let mut args = json!({"slot": 12});
        for (key, value) in more.as_object().unwrap() {
            args[key] = value.clone();
        }
        args
    };
    server.call(
        "mios_tmux_send_keys",
        last(json!({"keys": "echo CAP$((6*7))OK", "enter": true})),
    )?;
    until("the stored worker shows what was typed", || {
        server
            .call("mios_tmux_capture_pane", last(json!({"lines": 20})))
            .is_ok_and(|shown| shown.to_string().contains("CAP42OK"))
    })?;
    let state = told(&server.call("mios_tmux_pane_state", last(json!({})))?);
    assert_eq!(
        (&state["isAlive"], &state["parked"]),
        (&json!(true), &json!(true))
    );
    for slot in 1..=12 {
        server.call("mios_tmux_close_pane", json!({ "slot": slot }))?;
    }
    assert_eq!(
        told(&server.call("mios_tmux_list_slots", json!({}))?),
        json!([])
    );
    Ok(())
}

/// A phone shrinks the window, then a wide client takes over.
fn a_workspace_in_a_bare_session_follows_its_clients() -> Check {
    let desk = Desk::new(&[])?;
    let new = "new-session -d -s bare -e TMUXOS_SESSION_BARE=1 -x 240 -y 60 -P -F #{pane_id}";
    let bare = desk.tmux(new, &["sleep 300"])?;
    let ambient = desk.show(&bare, "#{socket_path},#{pid},#{session_id}")?;
    // The observer's program is not installed here; its pane must stay, or an adoption would undo itself.
    desk.tmux("set-option -g remain-on-exit on", &[])?;
    let call = |pane: &str, args: &[&str]| {
        let run = desk.within(run(desk.path("relay"))).args(args);
        run.env("TMUX", &ambient)
            .env("TMUX_PANE", pane)
            .env("SSH_TTY", "/dev/pts/test")
    };
    let hook = |pane: &str, event: &str| call(pane, &["--workspace-hook", event]).ok().map(drop);
    let untouched = || {
        let seen = desk.show(&bare, "#{window_panes} [#{@mios-workspace-head}]");
        seen.map(|seen| assert_eq!(seen, "1 []"))
    };
    hook(&bare, "ensure")?;
    untouched()?;
    // The server hands the same event to the installed program.
    let installed = "/usr/libexec/mios/mios-agent-relay";
    let ensure = call(&bare, &["run", "mios-mcp-server", "--workspace-ensure"]);
    match Path::new(installed).exists() {
        true => ensure.ok()?,
        false => ensure.refused(installed)?,
    };
    untouched()?;
    let head = desk.tmux("new-window -P -F #{pane_id}", &["sleep 300"])?;
    let window = desk.show(&head, "#{window_id}")?;
    let split = format!("split-window -d -P -F #{{pane_id}} -t {head}");
    let observer = desk.tmux(&split, &["sleep 300"])?;
    let worker = desk.tmux(&split, &["sleep 300"])?;
    let pid = desk.show(&worker, "#{pane_pid}")?;
    desk.mark(
        &head,
        &[
            ("@mios-workspace-head", &head),
            ("@mios-workspace-window", &window),
        ],
    )?;
    desk.mark(&observer, &[("@mios-workspace-observer-for", &head)])?;
    desk.mark(
        &worker,
        &[
            ("@mios-workspace-worker", &head),
            ("@mios-workspace-slot", "1"),
        ],
    )?;
    for (name, value) in [
        ("head", &head[..]),
        ("observer", &observer),
        ("view", "auto"),
    ] {
        desk.tmux(
            &format!("set-option -w -t {window} @mios-workspace-{name} {value}"),
            &[],
        )?;
    }
    for (width, height, visible) in [
        (59, 33, false),
        (274, 62, true),
        (152, 46, true),
        (85, 36, false),
        (180, 110, true),
    ] {
        let size = format!("{width}x{height}");
        // The test alone decides when the hook runs.
        desk.tmux(
            &format!("set-hook -wu -t {window} window-resized[100]"),
            &[],
        )?;
        desk.tmux(
            &format!("resize-window -t {window} -x {width} -y {height}"),
            &[],
        )?;
        hook(&head, "resize")?;
        let seen =
            "#{@mios-workspace-viewport} #{@mios-workspace-view} #{window_width}x#{window_height}";
        let seen = desk.show(&head, seen)?;
        let (seen, real) = seen.rsplit_once(' ').unwrap();
        assert_eq!(seen, format!("{real} auto"), "{size}");
        assert_eq!(desk.show(&head, "#{window_id}")?, window, "{size}");
        let now = desk.show(&worker, "#{window_id} #{pane_pid}")?;
        let (at, runs) = now.split_once(' ').unwrap();
        assert_eq!((at == window, runs), (visible, &pid[..]), "{size}");
        if (width, height) == (152, 46) {
            let layout = desk.show(&head, "#{@mios-workspace-layout}")?;
            assert_eq!(layout, "workers_expanded");
        }
    }
    hook(&bare, "ensure")?;
    untouched()?;
    // The same event does adopt a session without that mark.
    let new = "new-session -d -s plain -x 240 -y 60 -P -F #{pane_id}";
    let plain = desk.tmux(new, &["sleep 300"])?;
    hook(&plain, "ensure")?;
    assert_eq!(desk.show(&plain, "#{@mios-workspace-head}")?, plain);
    Ok(())
}

fn a_head_is_woken_once_and_only_when_it_can_listen() -> Check {
    let desk = Desk::new(&[])?;
    let new = "new-session -d -P -F #{pane_id} -s wake -x 192 -y 51";
    let head = desk.tmux(new, &["exec sleep 3600"])?;
    for (name, value) in [("head", &head[..]), ("viewport", "192x51")] {
        desk.tmux(
            &format!("set-option -w -t {head} @mios-workspace-{name} {value}"),
            &[],
        )?;
    }
    let (state, queue) = (desk.path("supervision.json"), desk.path("queue.json"));
    let mut now = 1000;
    let mut say = |mode: &str, mut request: Value| -> Got<(i32, Value)> {
        let run = desk.within(run(desk.path("relay"))).args([mode, &state]);
        now += 1;
        let run = match request.is_null() {
            true => run,
            false => {
                request["head_id"] = "head-1".into();
                request["now"] = now.into();
                let run = if mode == "--wake-tick" {
                    run.args(["--json"])
                } else {
                    run
                };
                run.input(&request.to_string())
            }
        };
        let done = run.done()?;
        let text = if done.out.is_empty() {
            &done.err
        } else {
            &done.out
        };
        Ok((
            done.code,
            serde_json::from_str(text).unwrap_or(json!(text.trim())),
        ))
    };
    let job = |job: &str, state: &str| json!({"head_id": "head-1", "job_id": job, "pane_id": "%9", "harness": "cli", "state": state, "signal_source": "typed_receipt"});
    let with = |mut job: Value, key: &str, value: Value| {
        job[key] = value;
        job
    };
    let register = json!({"action": "register_head", "head_pane": head, "socket": desk.path("mios-human"), "busy": false});
    assert_eq!(say("--supervise", register)?.0, 0);
    let tick = |jobs: Vec<Value>| json!({"observations": jobs, "wake_queue_path": queue, "tag_tmux": true});
    let pending = || desk.show(&head, "#{@mios-wake-pending}");

    // The finished job stays waiting through every refusal.
    let mut jobs = vec![with(
        job("t1", "done"),
        "evidence_digest",
        json!("sha256:1"),
    )];
    for (mark, wrong, right, reason) in [
        ("@mios-head-busy", "1", "0", "head_busy"),
        ("@mios-user-input-pending", "1", "0", "user_has_input"),
        (
            "@mios-mcp-owner",
            "stranger",
            "head-1",
            "target_owner_changed",
        ),
    ] {
        desk.mark(&head, &[(mark, wrong)])?;
        let (_, seen) = say("--wake-tick", tick(std::mem::take(&mut jobs)))?;
        let got = [&seen["decision"], &seen["reason"], &seen["wake_queued"]];
        assert_eq!(got, [&json!("skip"), &json!(reason), &json!(false)]);
        assert_eq!(seen["native_workspace_supported"], true, "{seen}");
        assert!(!Path::new(&queue).exists(), "{reason}");
        desk.mark(&head, &[(mark, right)])?;
    }
    let (_, woken) = say("--wake-tick", tick(vec![]))?;
    assert_eq!(
        (&woken["decision"], &woken["wake_queued"]),
        (&json!("wake_queued"), &json!(true))
    );
    let wake = word(&woken["wake"]["wake_id"]);
    assert!(Path::new(&queue).exists());
    assert_eq!(pending()?, wake);

    // What the timer runs: no request, every registered head.
    let (_, timer) = say("--wake-tick", Value::Null)?;
    let row = &timer["results"][0];
    assert_eq!(
        [&row["decision"], &row["reason"], &row["wake_queued"]],
        [
            &json!("skip"),
            &json!("outstanding_wake_active"),
            &json!(false)
        ]
    );
    let mut ack = json!({"action": "ack_wake", "wake_id": wake, "authenticated_head": false});
    assert_ne!(say("--supervise", ack.clone())?.0, 0);
    ack["authenticated_head"] = true.into();
    let (code, acked) = say("--supervise", ack)?;
    assert_eq!(
        (code, &acked["receipt_state"]),
        (0, &json!("recipient_ack"))
    );
    let (_, quiet) = say("--wake-tick", Value::Null)?;
    assert_eq!(
        (&quiet["quiescent"], &quiet["should_stop"]),
        (&json!(true), &json!(true))
    );
    let row = &quiet["results"][0];
    assert_eq!(
        (&row["decision"], &row["reason"]),
        (&json!("quiescent"), &json!("work_finished"))
    );
    assert_eq!(pending()?, "");

    // A pane that closes after its job was done is no news; a failure or a sign-in is not for a machine to answer.
    let sign_in = with(
        job("t3", "auth_needed"),
        "auth_challenge_id",
        json!("oauth-1"),
    );
    for (job, decision, reason) in [
        (job("t1", "exited"), "quiescent", "work_finished"),
        (job("t2", "failed"), "skip", "task_failed"),
        (sign_in, "skip", "task_needs_auth"),
    ] {
        let (_, seen) = say("--wake-tick", json!({"observations": [job]}))?;
        let got = [&seen["decision"], &seen["reason"], &seen["wake_queued"]];
        assert_eq!(got, [&json!(decision), &json!(reason), &json!(false)]);
    }
    let done = with(job("t4", "done"), "evidence_digest", json!("sha256:2"));
    let guess = with(done.clone(), "signal_source", json!("output_text"));
    let (code, seen) = say("--wake-tick", json!({"observations": [guess]}))?;
    assert_ne!(code, 0);
    has(&seen["error"].to_string(), &["output-text-only"])?;
    let mut claims = |job| {
        let request = json!({"action": "reconcile", "head_busy": false, "observations": [job]});
        Ok::<i32, Box<dyn std::error::Error>>(say("--supervise", request)?.0)
    };
    assert_ne!(
        claims(with(done.clone(), "transport_ack_only", json!(true)))?,
        0
    );
    assert_eq!(claims(done)?, 0);
    Ok(())
}

fn the_wake_timer_is_shipped_switched_off() -> Check {
    let wake = setting(&["mcp", "agents", "wake"]);
    for (key, value) in [
        ("enabled", toml::Value::from(false)),
        ("max_outstanding_wakes", 1.into()),
        ("quiescence_stops_wake", true.into()),
    ] {
        assert_eq!(wake.get(key), Some(&value), "{key}");
    }
    let (service, timer) = ("mios-workspace-wake.service", "mios-workspace-wake.timer");
    let gate = "%t/mios/supervision-state.json";
    let start = format!(
        "{} --wake-tick",
        setting(&["mcp", "agents", "binary"]).as_str().unwrap()
    );
    for (unit, section, key, value) in [
        (service, "Service", "Type", "oneshot"),
        (service, "Service", "NoNewPrivileges", "yes"),
        (service, "Unit", "ConditionPathExists", gate),
        (service, "Service", "ExecStart", &start),
        (timer, "Unit", "ConditionPathExists", gate),
        (timer, "Timer", "Unit", service),
    ] {
        assert!(setting(&["user_units"]).get(unit).is_some(), "{unit}");
        let values = unit_values(text(&format!("usr/lib/systemd/user/{unit}")), section, key);
        assert!(
            values.iter().any(|seen| seen.starts_with(value)),
            "{unit} {key}: {values:?}"
        );
    }
    Ok(())
}

fn a_peer_without_a_head_is_told_apart() -> Check {
    let folder = private();
    let resolve = || {
        let run = miosd("mios-workspace-peer").args(["--resolve", "head-node-00000000"]);
        run.env("MIOS_AGENT_RELAY_STATE", folder.path()).done()
    };
    assert_eq!(resolve()?.code, 75, "no relay state yet");
    write(
        &folder.path().join("state.json"),
        r#"{"agents":{},"messages":[]}"#,
    );
    let done = resolve()?;
    assert_eq!((done.code, &done.out[..]), (75, ""));
    Ok(())
}

fn a_peer_lookup_gets_no_input_and_ends_in_time() -> Check {
    let folder = private();
    let pid = std::process::id();
    let expires = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs()
        + 600;
    let head = json!({"expires": expires, "runtime_pid": pid, "runtime_start": start_time(&pid.to_string())});
    let state = json!({"agents": {"head-node-11111111": head}, "messages": []});
    write(&folder.path().join("state.json"), &state.to_string());
    let resolve = miosd("mios-workspace-peer").args(["--resolve", "head-node-11111111"]);
    let found = resolve.env("MIOS_AGENT_RELAY_STATE", folder.path()).ok()?;
    assert_eq!(found, "head-node-11111111\n");
    run("mkfifo").args([folder.path().join("in")]).ok()?;
    // Both ends of the pipe stay open, so a lookup that shared this input would never see its end.
    let open = r#"exec 3<>"$1/in"; exec bash tools/lib/miosd.sh mios-workspace-peer head-node-11111111 head-peer-00000000 --connect user@node --ssh "$2" <&3 3>&-"#;
    for (name, reply, why, time) in [
        (
            "asks",
            "cat >/dev/null; echo head-other-12345678",
            "unexpected peer identity",
            0..15,
        ),
        ("hangs", "exec sleep 60", "timed out", 19..30),
    ] {
        let ssh = stand_in(folder.path(), name, &format!("#!/bin/sh\n{reply}\n"));
        let began = Instant::now();
        let run = run("bash").args(["-c", open, "bash"]);
        let run = run.args([folder.path(), &ssh]);
        let run = run
            .env("MIOS_AGENT_RELAY_STATE", folder.path())
            .env("MIOS_ROOT", repo());
        let done = run.limit(40).done()?;
        assert_eq!(done.code, 1, "{name}: {}", done.err);
        has(&done.err, &[why])?;
        let took = began.elapsed().as_secs();
        assert!(time.contains(&took), "{name} took {took} s");
    }
    Ok(())
}

fn a_lane_is_shown_without_touching_it() -> Check {
    let folder = tempfile::tempdir()?;
    let top = folder.path().canonicalize()?;
    let (home, root) = (top.join("home"), top.join("repo"));
    let lane = root.join(".devloop/worktrees/claude-lane-a");
    fs::create_dir_all(&lane)?;
    fs::create_dir(&home)?;
    let view = |more: &[&str]| {
        let run = miosd("mios-lane-view").args(["--no-color", "--width", "28"]);
        let run = run.args([Path::new("--home"), &home, Path::new("--root"), &root]);
        run.args(more)
    };
    for name in ["no-such-lane", "lane-a"] {
        let shown = view(&["--once", name]).ok()?;
        has(shown.lines().next().unwrap(), &["wait"])?;
        has(&shown, &["waiting"])?;
    }
    let slug = regex::Regex::new("[^A-Za-z0-9]")?.replace_all(lane.to_str().unwrap(), "-");
    let folder = home.join(".claude/projects").join(&*slug);
    let transcript = |name: &str, text: &str| -> PathBuf {
        write(&folder.join(name), text);
        folder.join(name)
    };
    let user = |text: &str| json!({"type": "user", "message": {"content": text}}).to_string();
    let garbage = "not json\n{broken\n\0\n[1,2]\n".to_owned();
    let first = transcript("a.jsonl", &(garbage + &user("a \u{1b}[31mred\u{7}") + "\n"));
    OpenOptions::new()
        .append(true)
        .open(&first)?
        .write_all(b"\xff\n")?;
    let everything = || {
        run("find")
            .args([&top])
            .args(["-printf", "%p %s %T@\n"])
            .ok()
    };
    let before = everything()?;
    // By its name, then by its folder.
    for name in ["lane-a", lane.to_str().unwrap()] {
        let shown = view(&["--once", name]).ok()?;
        assert!(shown.starts_with("lane-a "), "{shown}");
        has(&shown, &["▶ a [31mred\n"])?;
        lacks(&shown, &["\u{1b}", "\u{7}"])?;
    }
    assert_eq!(everything()?, before, "it only reads");

    // The viewer runs until it is interrupted. A background job ignores that signal, so it gets the default back.
    transcript("a.jsonl", &(user("do the thing") + "\n"));
    let log = top.join("view.log");
    let out = fs::File::create(&log)?;
    let mut command = Command::new("env");
    command.args(["--default-signal=INT", "bash", "tools/lib/miosd.sh"]);
    command.args([
        "mios-lane-view",
        "--no-color",
        "--width",
        "28",
        "--tail",
        "0",
    ]);
    command.args([Path::new("--home"), &home, Path::new("--root"), &root]);
    command.arg("lane-a").current_dir(repo()).stdout(out);
    let mut viewer = command.spawn()?;
    let shown = |text: &str| {
        until(text, || {
            fs::read_to_string(&log).is_ok_and(|log| log.contains(text))
        })
    };
    let follow = || -> Check {
        shown("do the thing")?;
        let line = user("middle") + "\n";
        let mut grows = OpenOptions::new().append(true).open(&first)?;
        let (half, rest) = line.split_at(line.len() - 7);
        grows.write_all(half.as_bytes())?;
        // Longer than one refresh, so the viewer sees half a line.
        thread::sleep(Duration::from_millis(1200));
        lacks(&fs::read_to_string(&log)?, &["mid"])?;
        grows.write_all(rest.as_bytes())?;
        shown("middle")?;
        let second = transcript(
            "b.jsonl",
            &(user("do it") + "\n" + &user("another session") + "\n"),
        );
        let later = SystemTime::now() + Duration::from_secs(5);
        fs::File::options()
            .append(true)
            .open(&second)?
            .set_modified(later)?;
        shown("another session")?;
        transcript("b.jsonl", &(user("rotated") + "\n"));
        shown("rotated")
    }();
    run("kill").args(["-INT", &viewer.id().to_string()]).ok()?;
    let ended = until("the viewer ends", || {
        matches!(viewer.try_wait(), Ok(Some(_)))
    });
    if ended.is_err() {
        viewer.kill()?;
    }
    let status = viewer.wait()?;
    follow.and(ended)?;
    assert_eq!(status.code(), Some(0));
    Ok(())
}

/// The terminal entry with stand-ins for every program it starts.
fn only_a_bare_terminal_session_opts_out_of_the_workspace() -> Check {
    let folder = private();
    let dir = folder.path();
    let script = text("usr/libexec/mios/mios-terminal");
    let own = dir.join("mios-toml-get").display().to_string();
    stand_in(
        dir,
        "mios-terminal",
        &script.replace("/usr/bin/mios-toml-get", &own),
    );
    stand_in(dir, "mios-toml-get", "#!/bin/sh\necho shell\n");
    stand_in(dir, "miosd", "#!/bin/sh\n");
    let gen = "#!/bin/sh\n[ \"$1\" != terminal-config ] || printf '%s\\n' human session AI watch run app terminal / /none/sockets\n";
    stand_in(dir, "mios-gen", gen);
    // No session exists yet.
    let tmux = "#!/bin/sh\necho \"$@\" >> \"$TMUX_LOG\"\ncase \" $* \" in *' has-session '*) exit 1;; esac\n";
    stand_in(dir, "tmux", tmux);
    let start = |option: &str| -> Got<(String, String)> {
        let log = dir.join(option);
        write(&log, "");
        let out = run(dir.join("mios-terminal"))
            .args([option])
            .path_first(dir)
            .env("TMUX_LOG", &log)
            .env("MIOS_TERMINAL_TEST_SOCKET_DIR", dir)
            .env("MIOS_TERMINAL_TEST_SOCKET", "mios-tmuxos-test-flags")
            .env("MIOS_TERMINAL_TEST_GEN", dir.join("mios-gen"))
            .env("MIOS_TERMINAL_TEST_MIOSD", dir.join("miosd"))
            .ok()?;
        Ok((out, fs::read_to_string(log)?))
    };
    has(&start("--help")?.0, &["--new", "--bare", "--session"])?;
    for (option, bare) in [("--new", false), ("--bare", true)] {
        let (_, ran) = start(option)?;
        let made: Vec<_> = ran.lines().filter(|l| l.contains("new-session")).collect();
        assert_eq!(made.len(), 1, "{option}: {ran}");
        assert_eq!(
            made[0].contains("-e TMUXOS_SESSION_BARE=1"),
            bare,
            "{option}"
        );
        assert_eq!(ran.contains("@mios-bare 1"), bare, "{option}");
    }
    Ok(())
}

const CASES: &[Case] = &[
    (
        "the first turn of a managed client waits for its own catalog",
        agy::the_first_turn_waits_for_the_clients_own_catalog,
    ),
    (
        "workers fill the column under the observer",
        workers_fill_the_column_under_the_observer,
    ),
    (
        "one empty cell waits to be claimed",
        one_empty_cell_waits_to_be_claimed,
    ),
    (
        "a server lists only the workers it opened",
        a_server_lists_only_the_workers_it_opened,
    ),
    (
        "a parked fleet worker needs its storage and its receipt",
        a_parked_fleet_worker_needs_its_storage_and_its_receipt,
    ),
    (
        "twelve workers run at once, most of them out of view",
        twelve_workers_run_at_once_most_of_them_out_of_view,
    ),
    (
        "a workspace in a bare session follows its clients",
        a_workspace_in_a_bare_session_follows_its_clients,
    ),
    (
        "a head is woken once and only when it can listen",
        a_head_is_woken_once_and_only_when_it_can_listen,
    ),
    (
        "the wake timer is shipped switched off",
        the_wake_timer_is_shipped_switched_off,
    ),
    (
        "a peer without a head is told apart",
        a_peer_without_a_head_is_told_apart,
    ),
    (
        "a peer lookup gets no input and ends in time",
        a_peer_lookup_gets_no_input_and_ends_in_time,
    ),
    (
        "a lane is shown without touching it",
        a_lane_is_shown_without_touching_it,
    ),
    (
        "only a bare terminal session opts out of the workspace",
        only_a_bare_terminal_session_opts_out_of_the_workspace,
    ),
];

#[test]
fn workers() {
    table(CASES);
}
