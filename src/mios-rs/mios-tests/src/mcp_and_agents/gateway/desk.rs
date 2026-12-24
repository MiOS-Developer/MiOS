// AI-hint: Tests of the workspace on a desktop's own tmux server: visible workers beside the person's panes, its layouts at every size, and panes that changed hands.
// AI-related: tools/native/mios-agent-relay/src/main.rs, tools/native/mios-agent-relay/src/front/desk.rs, tools/native/mios-agent-relay/src/front/panes.rs, usr/libexec/mios/mios-terminal
use super::*;

const SHELL: &str = "/bin/bash --noprofile --norc";
const NOTHING: &str = "exec /usr/bin/sleep infinity";

fn number(key: &str) -> usize {
    let value = setting(&["mcp", "tmux", "workspace", key]).as_integer();
    value.unwrap() as usize
}

/// A person's terminal: a tmux server of its own, with one pane.
struct Desk {
    home: Home,
    socket: PathBuf,
    session: &'static str,
    /// The person's pane.
    own: String,
}
impl Desk {
    fn new(home: Home) -> Res<Desk> {
        let name = setting(&["keybindings", "socket_name"]).as_str().unwrap();
        Desk::sized(home, name, 180, 48)
    }
    fn sized(home: Home, socket: &str, width: u16, height: u16) -> Res<Desk> {
        // The shipped metrics program may be missing here, and its pane would close at once.
        let host = home.at("host.toml");
        let quiet = format!("[mcp.tmux.workspace]\nresource_command = {NOTHING:?}\n");
        fs::write(&host, fs::read_to_string(&host)? + &quiet)?;
        let mut desk = Desk {
            socket: home.at(socket),
            home,
            session: setting(&["keybindings", "terminal_session"])
                .as_str()
                .unwrap(),
            own: String::new(),
        };
        let (width, height) = (width.to_string(), height.to_string());
        let size = ["-x", &width, "-y", &height];
        let start = [
            "new-session",
            "-d",
            "-s",
            desk.session,
            "-P",
            "-F",
            "#{pane_id}",
        ];
        desk.own = desk.tmux(&[&start[..], &size, &[SHELL]].concat())?;
        Ok(desk)
    }
    fn tmux(&self, words: &[&str]) -> Res<String> {
        let start = run("tmux")
            .args(["-S"])
            .args([&self.socket])
            .args(["-f", "/dev/null"]);
        let out = self.home.dress(start.args(words)).limit(10).ok()?;
        Ok(out.trim_end_matches('\n').to_owned())
    }
    fn show(&self, pane: &str, format: &str) -> Res<String> {
        self.tmux(&["display-message", "-p", "-t", pane, format])
    }
    /// The panes of the window that holds this one.
    fn panes(&self, of: &str) -> Res<Vec<String>> {
        let list = self.tmux(&["list-panes", "-t", of, "-F", "#{pane_id}"])?;
        Ok(list.lines().map(str::to_owned).collect())
    }
    fn all(&self) -> Res<String> {
        self.tmux(&["list-panes", "-a", "-F", "#{pane_id} #{pane_pid}"])
    }
    fn windows(&self) -> Res<String> {
        self.tmux(&["list-windows", "-t", self.session, "-F", "#{window_id}"])
    }
    fn screen(&self, pane: &str) -> Res<String> {
        self.tmux(&["capture-pane", "-p", "-t", pane])
    }
    fn resize(&self, window: &str, width: usize, height: usize) -> Check {
        let (width, height) = (width.to_string(), height.to_string());
        self.tmux(&["resize-window", "-t", window, "-x", &width, "-y", &height])?;
        Ok(())
    }
    /// What tmux tells a program in this pane about its server.
    fn witness(&self, pane: &str) -> Res<String> {
        let id = self.show(pane, "#{session_id}")?;
        let pid = self.show(pane, "#{pid}")?;
        Ok(format!(
            "{},{pid},{}",
            self.socket.display(),
            id.trim_start_matches('$')
        ))
    }
    /// An MCP server whose client works in this pane.
    fn client(&self, pane: &str) -> Res<Client> {
        let mut command = self.home.command(&["--tmux-only"]);
        command.env("MIOS_TMUX_UI_SOCKET", &self.socket);
        command.env("MIOS_TMUX_UI_PANE", pane);
        Client::start(command)
    }
    /// The same, with this many workers at work.
    fn staffed(&self, head: &str, count: usize) -> Res<Client> {
        let client = self.client(head)?;
        assert!(
            workers(&client)?.is_empty(),
            "a connection alone starts no idle workers"
        );
        for slot in 1..=count {
            let text = format!("ADMITTED-{slot}");
            assert_eq!(
                client.in_slot(slot, &format!("printf {text}"))?.output()?,
                text
            );
        }
        let mut panes: Vec<_> = workers(&client)?.into_values().collect();
        panes.sort();
        panes.dedup();
        assert_eq!(panes.len(), count);
        Ok(client)
    }
    /// Asks the workspace program for ACTION under the shipped policy.
    fn workspace(&self, action: &str, head: Option<&str>, more: Value) -> Res<Value> {
        let server = repo().canonicalize()?.join("tools/lib/native.sh");
        let server = format!("{} mios-agent-relay run mios-mcp-server", server.display());
        let mut request = json!({"action": action, "adapter": server, "adapter_python": "/usr/bin/env",
            "workspace": setting(&["mcp", "tmux", "workspace"]),
            "human_socket": setting(&["keybindings", "socket_name"]),
            "session": self.session, "directory": self.home.dir.path(), "socket": self.socket});
        request["workspace"]["resource_command"] = NOTHING.into();
        if let Some(head) = head {
            request["head"] = head.into();
        }
        let request = request.as_object_mut().unwrap();
        request.extend(more.as_object().unwrap().clone());
        let start = run(relay()?)
            .args(["--workspace"])
            .input(&json!(request).to_string());
        let done = self.home.dress(start).done()?;
        let receipt: Value = serde_json::from_str(&done.out)?;
        match done.code == 0 && receipt["ok"] == true {
            true => Ok(receipt["result"].clone()),
            false => Err(format!("{} {}", receipt["error"], done.err).into()),
        }
    }
    /// Opens the workspace, or finds the one that is open, and gives its head.
    fn opened(&self, more: Value) -> Res<String> {
        let latch = self.home.dir.path().file_name().unwrap().to_str();
        let mut words = json!({"latch": latch, "command": SHELL, "observer_command": NOTHING});
        let own = words.as_object_mut().unwrap();
        own.extend(more.as_object().unwrap().clone());
        let head = self.workspace("open", None, words)?["head"].clone();
        Ok(head.as_str().ok_or("no head")?.to_owned())
    }
    fn head(&self) -> Res<String> {
        self.opened(json!({}))
    }
    /// A sleeping pane that waits for worker 1, as a released worker leaves it.
    fn reservation(&self, head: &str) -> Res<String> {
        let client = self.staffed(head, 1)?;
        let pane = workers(&client)?[&1].clone();
        let owner = self.show(&pane, "#{@mios-mcp-owner}")?;
        let released = json!({"slot": 1, "pane": pane, "owner": owner});
        let released = self.workspace("release", Some(head), released)?;
        assert!(
            released["managed"] == true && released["pane"] == *pane,
            "{released}"
        );
        until("the released pane sleeps", 10, || {
            self.show(&pane, "#{pane_current_command}")
                .is_ok_and(|now| now == "sleep")
        })?;
        Ok(pane)
    }
    /// A new shell in the pane, which nobody announced; gives its process.
    fn replaced(&self, pane: &str) -> Res<String> {
        self.tmux(&["respawn-pane", "-k", "-t", pane, SHELL])?;
        self.show(pane, "#{pane_pid}")
    }
    /// The pane still runs that shell, and saw nothing of the refused command.
    fn untouched(&self, pane: &str, pid: &str, text: &str) -> Check {
        assert_eq!(
            self.show(pane, "#{pane_pid} #{pane_current_command}")?,
            format!("{pid} bash")
        );
        lacks(&self.screen(pane)?, &[text])
    }
}
impl Drop for Desk {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]);
    }
}

/// Pane of each worker, by slot.
fn workers(client: &Client) -> Res<HashMap<i64, String>> {
    let rows = client.slots()?;
    let row = |row: &Value| Some((row["slot"].as_i64()?, row["paneId"].as_str()?.to_owned()));
    Ok(rows.iter().filter_map(row).collect())
}

/// `let desk = desk!();` on a machine that has the programs.
macro_rules! desk {
    () => {
        Desk::new(home!())?
    };
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}
impl Cell {
    fn apart(&self, other: &Cell) -> bool {
        self.left + self.width <= other.left
            || other.left + other.width <= self.left
            || self.top + self.height <= other.top
            || other.top + other.height <= self.top
    }
}

/// The shown panes: each lies inside the window, and none on another.
fn cells(desk: &Desk, window: &str, width: usize, height: usize) -> Res<HashMap<String, Cell>> {
    let format = "#{pane_id} #{pane_left} #{pane_top} #{pane_width} #{pane_height}";
    let rows = desk.tmux(&["list-panes", "-t", window, "-F", format])?;
    let mut cells = HashMap::new();
    for row in rows.lines() {
        let (pane, row) = row.split_once(' ').unwrap();
        let row: Vec<usize> = row.split(' ').map(|n| n.parse().unwrap()).collect();
        let cell = Cell {
            left: row[0],
            top: row[1],
            width: row[2],
            height: row[3],
        };
        assert!(cell.width > 0 && cell.height > 0, "{pane} {cell:?}");
        assert!(
            cell.left + cell.width <= width && cell.top + cell.height <= height,
            "{pane} {cell:?}"
        );
        for (other, placed) in &cells {
            assert!(
                cell.apart(placed),
                "{pane} {cell:?} lies on {other} {placed:?}"
            );
        }
        cells.insert(pane.to_owned(), cell);
    }
    Ok(cells)
}

pub const CASES: &[Case] = &[
    (
        "twelve visible workers work at once and share no slot",
        || {
            let desk = desk!();
            let client = desk.staffed(&desk.own, 12)?;
            let ready = desk.home.at("ready");
            fs::create_dir(&ready)?;
            let ready = ready.display();
            let command = |slot: usize| {
                format!(
                "touch {ready}/{slot}; for i in $(seq 1 300); do test $(ls {ready} | wc -l) -lt 12 || break; sleep .1; done; \
                 test $(ls {ready} | wc -l) -eq 12 && printf WORKER-{slot}"
            )
            };
            let begin = |slot| client.begin(RUN, json!({"slot": slot, "command": command(slot)}));
            let runs: Vec<_> = (1..=12).map(begin).collect::<Res<_>>()?;
            for (slot, run) in (1..).zip(runs) {
                assert_eq!(run.given()?.output()?, format!("WORKER-{slot}"));
            }
            assert_eq!(workers(&client)?.len(), 12);
            Ok(())
        },
    ),
    (
        "a worker that is a head itself has workers of its own",
        || {
            let desk = desk!();
            let mut parent = desk.staffed(&desk.own, 1)?;
            let inner = workers(&parent)?[&1].clone();
            // tmux knows no directory for a pane while a program in it ends, and such a head is refused.
            let mut calm = 0;
            until("its shell is back at the prompt", 30, || {
                let now = desk.show(&inner, "#{pane_current_command}#{pane_current_path}");
                calm = now.map_or(0, |now| (calm + 1) * i32::from(now.starts_with("bash/")));
                calm == 10
            })?;
            let mut child = desk.staffed(&inner, 1)?;
            assert_ne!(workers(&child)?[&1], inner);
            assert_eq!(desk.panes(&desk.own)?.len(), 3);
            for client in [&parent, &child] {
                let rows = client.slots()?;
                assert!(
                    rows.len() == 1 && rows[0]["slot"] == 1 && rows[0]["isolated"] == false,
                    "{rows:?}"
                );
            }
            child.close()?;
            assert_eq!(desk.panes(&desk.own)?.len(), 2);
            assert_eq!(parent.shell("printf SURVIVED")?.output()?, "SURVIVED");
            parent.close()?;
            assert_eq!(desk.panes(&desk.own)?, [&*desk.own]);
            Ok(())
        },
    ),
    (
        "neither a timeout nor closing takes a pane of the person",
        || {
            let desk = desk!();
            let split = [
                "split-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &desk.own,
                SHELL,
            ];
            desk.tmux(&split)?;
            let before = desk.all()?;
            let client = desk.client(&desk.own)?;
            let late = client.call(RUN, json!({"command": "sleep 30", "timeoutSeconds": 1}))?;
            assert!(late.error && late.data["timedOut"] == true, "{late:?}");
            assert_eq!(desk.all()?, before);
            client.call("mios_tmux_close_pane", json!({"slot": "all"}))?;
            assert_eq!(desk.all()?, before);
            Ok(())
        },
    ),
    (
        "on the default socket the workspace is the caller's, whichever session is in front",
        || {
            let mut desk = Desk::sized(home!(), "default", 180, 48)?;
            let own = desk.own.clone();
            desk.tmux(&[
                "rename-session",
                "-t",
                desk.session,
                "operator-chosen-session",
            ])?;
            desk.session = "operator-chosen-session";
            desk.home.set("TMUX", desk.witness(&own)?);
            desk.home.set("TMUX_PANE", &own);
            desk.tmux(&["new-session", "-d", "-s", "unrelated", SHELL])?;
            let mut client = desk.staffed(&own, 1)?;
            assert_eq!(
                desk.show(&workers(&client)?[&1], "#{session_name}")?,
                desk.session
            );
            assert_eq!(desk.panes(&own)?.len(), 2);
            client.close()?;
            let head = desk.head()?;
            desk.home.set("TMUX_PANE", &head);
            let count = number("worker_panes");
            let client = desk.staffed(&head, count)?;
            assert_eq!(workers(&client)?.len(), count);
            assert_eq!(desk.show(&head, "#{session_name}")?, desk.session);

            // The window's own resize hook finds its head there too.
            drop(client);
            let window = desk.show(&head, "#{window_id}")?;
            desk.resize(&window, 61, 70)?;
            until("the hook lays the window out as a portrait", 10, || {
                desk.show(&window, "#{@mios-workspace-layout}")
                    .is_ok_and(|layout| layout == "portrait")
            })?;
            assert_eq!(desk.panes(&window)?.len(), 2);
            Ok(())
        },
    ),
    (
        "the chosen directory holds for every pane, and a missing one opens nothing",
        || {
            let desk = desk!();
            let project = desk.home.at("project with spaces #{session_name}");
            fs::create_dir(&project)?;
            let head = desk.opened(json!({"directory": project}))?;
            let client = desk.staffed(&head, number("worker_panes"))?;
            let window = desk.show(&head, "#{@mios-workspace-window}")?;
            let mut owned: Vec<_> = workers(&client)?.into_values().collect();
            for role in ["observer", "resource", "anchor"] {
                owned.push(desk.show(&window, &format!("#{{@mios-workspace-{role}}}"))?);
            }
            owned.push(head);
            for pane in &owned {
                assert!(pane.starts_with('%') && *pane != desk.own, "{owned:?}");
                assert_eq!(
                    desk.show(pane, "#{pane_current_path}")?,
                    project.display().to_string()
                );
            }
            owned.sort();
            owned.dedup();
            assert_eq!(owned.len(), number("worker_panes") + 4);
            let before = desk.all()?;
            let missing =
                json!({"directory": project.join("missing"), "session": "invalid-directory"});
            let refused = desk.opened(missing).unwrap_err().to_string();
            has(&refused, &["existing absolute path"])?;
            assert_eq!(desk.all()?, before);
            Ok(())
        },
    ),
    (
        "a small terminal shows the head and the monitor, and one workspace is reused",
        || {
            let name = setting(&["keybindings", "socket_name"]).as_str().unwrap();
            let desk = Desk::sized(home!(), name, 80, 20)?;
            let head = desk.head()?;
            assert_eq!(desk.panes(&head)?.len(), 2);
            assert_eq!(desk.show(&head, "#{pane_current_command}")?, "bash");
            let (before, windows) = (desk.all()?, desk.windows()?);
            assert_eq!(
                windows.lines().count(),
                2,
                "the storage is not among the person's windows"
            );
            assert_eq!(desk.head()?, head);
            assert_eq!(desk.all()?, before);
            let client = desk.staffed(&head, 1)?;
            let shown = desk.workspace("focus", Some(&head), json!({"target": "next"}))?;
            assert_eq!(shown["active"], *workers(&client)?[&1]);
            assert_ne!(desk.show(&head, "#{session_name}")?, desk.session);
            assert_eq!(desk.head()?, head, "a hidden head is found again");
            assert_eq!(desk.windows()?, windows);
            Ok(())
        },
    ),
    (
        "the terminal's agents and AI actions show the workspace that is open",
        || {
            let desk = desk!();
            let head = desk.head()?;
            let window = desk.show(&head, "#{@mios-workspace-window}")?;
            desk.resize(&window, 80, 19)?;
            desk.workspace("resize", Some(&head), json!({}))?;
            desk.workspace("focus", Some(&head), json!({"target": "next"}))?;
            let (before, windows) = (desk.all()?, desk.windows()?);
            // The script starts installed programs; here the built ones stand in their places.
            let at = |name: &str| desk.home.at(name).display().to_string();
            let lib = repo().canonicalize()?.join("tools/lib");
            let server = format!(
                "#!/bin/sh\nexec {}/native.sh mios-agent-relay run mios-mcp-server \"$@\"\n",
                lib.display()
            );
            stand_in(desk.home.dir.path(), "mios-mcp-server", &server);
            let get = "#!/bin/bash\nexec -a mios-toml-get \"${MIOS_MIOSD_BIN:-miosd}\" \"$@\"\n";
            stand_in(desk.home.dir.path(), "mios-toml-get", get);
            let mut script = text("usr/libexec/mios/mios-terminal").to_owned();
            for (installed, built) in [
                ("/usr/bin/mios-toml-get", at("mios-toml-get")),
                ("/usr/bin/mios-gen", at("mios-gen")),
                ("/usr/libexec/mios/mios-gen", at("mios-gen")),
                ("/usr/libexec/mios/mios-mcp-server", at("mios-mcp-server")),
            ] {
                has(&script, &[installed])?;
                script = script.replace(installed, &built);
            }
            let script = stand_in(desk.home.dir.path(), "mios-terminal", &script);
            for action in ["agents", "agents", "ai"] {
                let start = run("bash").args([&script]).args(["--action", action]);
                let start = desk.home.dress(start);
                let start = start
                    .env("TMUX", desk.witness(&head)?)
                    .env("TMUX_PANE", &head);
                start.limit(150).ok()?;
                assert_eq!(
                    (desk.windows()?, desk.all()?),
                    (windows.clone(), before.clone()),
                    "{action}"
                );
            }
            let observer = desk.show(&window, "#{@mios-workspace-observer}")?;
            assert_eq!(desk.show(&observer, "#{window_id}")?, window);
            Ok(())
        },
    ),
    (
        "the workspace fits every size, and its workers keep running",
        || {
            let desk = desk!();
            let head = desk.head()?;
            let count = number("worker_panes");
            // The head, metrics, the monitor and the cell that waits for a first worker.
            let idle = 3 + usize::from(
                setting(&["mcp", "tmux", "workspace", "empty_spawn_cell"])
                    .as_bool()
                    .unwrap(),
            );
            assert_eq!(desk.panes(&head)?.len(), idle);
            let mut client = desk.staffed(&head, count)?;
            let panes = desk.panes(&head)?;
            assert!(
                panes.len() == 3 + count && !panes.contains(&desk.own),
                "{panes:?}"
            );
            let mut pids = HashMap::new();
            for pane in workers(&client)?.into_values() {
                let pid = desk.show(&pane, "#{pane_pid}")?;
                pids.insert(pane, pid);
            }
            let window = desk.show(&head, "#{window_id}")?;
            for (width, height, layout) in [
                (61, 70, "workers_expanded"), // room for the head and a tile for each worker
                (46, 70, "portrait"),
                (160, 48, "desktop"),
                (80, 19, "compact"),
                (46, 18, "compact"),
                (213, 55, "desktop"),
            ] {
                let size = format!("{width}x{height}");
                desk.resize(&window, width, height)?;
                let made = desk.workspace("resize", Some(&head), json!({}))?;
                assert_eq!(made["layout"], layout, "{size}");
                let cells = cells(&desk, &window, width, height)?;
                // A title above the panes takes one line.
                let title = ["compact_border_status", "desktop_border_status"]
                    [usize::from(layout == "desktop")];
                let title = setting(&["mcp", "tmux", "workspace", title]).as_str();
                let top = usize::from(title == Some("top"));
                let role = |name: &str| cells[made[name].as_str().unwrap()];
                assert_eq!(desk.windows()?.lines().count(), 2, "{size}");
                for (pane, pid) in &pids {
                    assert_eq!(desk.show(pane, "#{pane_pid}")?, *pid, "{size}");
                }
                if layout == "workers_expanded" {
                    assert!(
                        cells.len() == 1 + count && cells.contains_key(&head),
                        "{size} {cells:?}"
                    );
                    assert!(
                        pids.keys().all(|pane| cells.contains_key(pane)),
                        "{size} {cells:?}"
                    );
                    continue;
                }
                if layout == "desktop" {
                    assert_eq!(cells.len(), 3 + count, "{size}");
                    let (chat, metrics, monitor) =
                        (cells[&head], role("resource"), role("observer"));
                    let left = setting(&["mcp", "tmux", "workspace", "layout", "left_roles"]);
                    let chat_first = left[0].as_str() == Some("chat");
                    let (above, below) = if chat_first {
                        (chat, metrics)
                    } else {
                        (metrics, chat)
                    };
                    assert_eq!((above.left, above.top, below.left), (0, top, 0), "{size}");
                    assert!(below.top > above.top + above.height, "{size}");
                    assert!(monitor.left > chat.width, "{size}");
                    for pane in pids.keys() {
                        let worker = cells[pane];
                        let right =
                            worker.left > chat.width && worker.top > monitor.top + monitor.height;
                        assert!(right, "{size} {worker:?}");
                    }
                    continue;
                }
                // The monitor stands above the agent in front; the others go on out of sight.
                assert_eq!(cells.len(), 2, "{size}");
                let (active, monitor) = (role("active"), role("observer"));
                assert_eq!(
                    (monitor.left, monitor.top, active.left),
                    (0, top, 0),
                    "{size}"
                );
                assert_eq!((monitor.width, active.width), (width, width), "{size}");
                assert!(
                    active.top > monitor.height && monitor.height < active.height,
                    "{size}"
                );
                assert_eq!(active.height + monitor.height + 1 + top, height, "{size}");
                assert!(
                    active.height >= number("minimum_head_rows").min(height - 4),
                    "{size}"
                );
                assert_eq!(client.in_slot(2, "printf HIDDEN")?.output()?, "HIDDEN");
                assert_eq!(workers(&client)?.len(), count);
                let next = desk.workspace("focus", Some(&head), json!({"target": "next"}))?
                    ["active"]
                    .clone();
                assert_ne!(next, made["active"], "{size}");
                assert_eq!(
                    desk.show(next.as_str().unwrap(), "#{window_id}")?,
                    window,
                    "{size}"
                );
                assert_eq!(desk.panes(&window)?.len(), 2, "{size}");
                assert_eq!(client.in_slot(1, "printf VISIBLE")?.output()?, "VISIBLE");
                let foreign = desk.workspace("focus", Some(&head), json!({"target": desk.own}));
                has(&foreign.unwrap_err().to_string(), &["not a member"])?;
            }
            let slots = client.call("mios_workspace_slots", json!({}))?.good()?;
            let slots = slots["slots"].as_array().unwrap().iter();
            let dynamic: Vec<_> = slots.filter(|row| row["dynamic"] == true).collect();
            let dynamic: Vec<_> = dynamic
                .iter()
                .map(|row| row["paneId"].as_str().unwrap().to_owned())
                .collect();
            client.close()?;
            let left = desk.tmux(&["list-panes", "-a", "-F", "#{pane_id}"])?;
            let idles = left
                .lines()
                .any(|pane| dynamic.iter().any(|gone| gone == pane));
            assert!(!idles, "a closed worker became an idle reservation");
            assert_eq!(desk.panes(&head)?.len(), idle);
            assert_eq!(desk.show(&desk.own, "#{pane_id}")?, desk.own);
            Ok(())
        },
    ),
    (
        "a waiting pane is taken only while it is the one that was left",
        || {
            let desk = desk!();
            let head = desk.head()?;
            let waiting = desk.reservation(&head)?;
            let mut client = desk.staffed(&head, 1)?;
            assert_eq!(workers(&client)?[&1], waiting);
            client.close()?;

            let waiting = desk.reservation(&head)?;
            let pid = desk.replaced(&waiting)?;
            let mut client = desk.client(&head)?;
            client
                .shell("printf FORGED")?
                .refused("reservation witness changed")?;
            desk.untouched(&waiting, &pid, "FORGED")?;
            client.close()?;
            desk.untouched(&waiting, &pid, "FORGED")
        },
    ),
    (
        "a worker whose shell was replaced is refused and left alone",
        || {
            let desk = desk!();
            let head = desk.head()?;
            let mut client = desk.staffed(&head, 1)?;
            let pane = workers(&client)?[&1].clone();
            let first = desk.show(&pane, "#{pane_pid}")?;
            let pid = desk.replaced(&pane)?;
            assert_ne!(pid, first);
            client
                .shell("printf REPLACED")?
                .refused("process witness changed")?;
            assert!(workers(&client)?.is_empty());
            desk.untouched(&pane, &pid, "REPLACED")?;
            client.close()?;
            desk.untouched(&pane, &pid, "REPLACED")
        },
    ),
    (
        "the chooser reads keys, redraws, and starts no client that is not installed",
        || {
            let desk = desk!();
            let agent =
                |n: i32| json!({"name": format!("client{n}"), "installed": false, "mcp": true});
            let agents: Vec<_> = (1..8).map(agent).collect();
            let menu = json!({"workspace": setting(&["mcp", "tmux", "workspace"]),
            "colors": setting(&["colors"]), "agents": agents});
            fs::write(desk.home.at("menu.json"), menu.to_string())?;
            let own = &*desk.own;
            desk.tmux(&["set-option", "-w", "-t", own, "remain-on-exit", "on"])?;
            let menu = format!(
                "'{}' --workspace-menu < '{}'",
                relay()?.display(),
                desk.home.at("menu.json").display()
            );
            desk.tmux(&["respawn-pane", "-k", "-t", own, &menu])?;
            let shows = |wanted: &str| -> Res<String> {
                until(wanted, 10, || {
                    desk.screen(own).is_ok_and(|screen| screen.contains(wanted))
                })?;
                desk.screen(own)
            };
            has(&shows("Client>")?, &["Choose a head CLI"])?;
            let pid = desk.show(own, "#{pane_pid}")?;
            let keys = |text: &str| desk.tmux(&["send-keys", "-t", own, text, "Enter"]);
            keys("client1")?;
            shows("Choose an installed client")?;
            assert_eq!(desk.show(own, "#{pane_pid}")?, pid);
            desk.resize(own, 80, 8)?;
            has(
                &shows("f: compact/auto")?,
                &["Choose a head CLI", "client1"],
            )?;
            keys("n")?;
            shows("client4")?;
            keys("n")?;
            shows("client7")?;
            keys("q")?;
            until("the chooser ends", 10, || {
                desk.show(own, "#{pane_dead}").is_ok_and(|dead| dead == "1")
            })?;
            assert_eq!(desk.show(own, "#{pane_dead_status}")?, "0");
            Ok(())
        },
    ),
];
