// AI-hint: Tests of the AI workspace layout on private tmux servers: opening, resizing, the agents grid and its pages, and a flood of terminal resizes.
// AI-related: src/mios-rs/mios-tests/src/terminal_tmux/tmux_os.rs, tools/native/mios-agent-relay/src/workspace_hook.rs, tools/native/mios-agent-relay/src/main.rs, usr/share/mios/mios.toml
use super::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const HOST: &str = "[terminal.desktop.layout.workspace]\nresource_command = \"exec sleep 3600\"\nvisible_workers = 12\n";
/// Agents on one page, as HOST sets it; without a limit the grid makes its tiles smaller for every further agent.
const MOST: usize = 12;
fn workspace_setting(key: &str) -> i64 {
    workspace_policy()[key].as_integer().unwrap()
}

/// A private server without any configuration, holding one session called main.
fn plain(columns: u32, rows: u32) -> Out<Os> {
    need(&["mios-agent-relay"])?;
    let os = Os::new(HOST)?;
    os.t(&format!(
        "-f /dev/null new-session -d -s main -x {columns} -y {rows} sleep 3600"
    ))?;
    os.t(&format!("set -g default-shell {}", os.at("bin/pane-shell")))?;
    Ok(os)
}
/// One request to the workspace program, with the shipped settings.
fn request(os: &Os, action: &str, session: &str, more: Value) -> Run {
    let mut policy = serde_json::to_value(workspace_policy()).unwrap();
    policy["visible_workers"] = json!(MOST);
    policy["resource_command"] = json!("sleep 3600");
    let mut request = json!({
        "action": action, "session": session, "directory": "/tmp", "workspace": policy,
        "socket": os.t("display -p #{socket_path}").unwrap_or_else(|_| os.at("tmux-0/none")),
        "adapter": os.at("bin/mios-mcp-server"), "adapter_python": "/usr/bin/env",
        "human_socket": setting(&["terminal", "desktop", "namespace"]).as_str(),
        "latch": format!("mios-latch-{session}"), "command": "sleep 3600",
        "observer_command": "sleep 3600",
    });
    for (key, value) in more.as_object().unwrap() {
        request[key] = value.clone();
    }
    let run = os.run("mios-agent-relay").args(["--workspace"]);
    run.input(&request.to_string())
}
fn call(os: &Os, action: &str, session: &str, more: Value) -> Out<Value> {
    let answer: Value = serde_json::from_str(&request(os, action, session, more).ok()?)?;
    assert_eq!(answer["ok"], true, "{answer}");
    Ok(answer["result"].clone())
}
fn open(os: &Os, session: &str) -> Out<String> {
    let result = call(os, "open", session, json!({}))?;
    let head = result["head"].as_str().unwrap().to_string();
    assert!(head.starts_with('%'), "{result}");
    assert!(os.sessions()?.contains(&session.into()));
    Ok(head)
}

const CASES: &[Case] = &[
    (
        "a missing session is made, and made again after it was killed",
        || {
            let os = plain(200, 60)?;
            assert!(!os.sessions()?.contains(&"work".into()));
            let head = open(&os, "work")?;
            // Only the empty cell that shows where agents appear, no agent nobody asked for.
            let format = "#{?#{@mios-workspace-worker},#{pane_id}|#{@mios-workspace-reserved}|#{pane_title},}";
            let cells = |os: &Os| -> Out<Vec<String>> {
                let all = os.tmux(&["list-panes", "-a", "-F", format])?;
                Ok(all
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect())
            };
            let before = cells(&os)?;
            let policy = setting(&["mcp", "tmux", "workspace"]);
            assert_eq!(
                before.len(),
                usize::from(policy["empty_spawn_cell"].as_bool().unwrap())
            );
            let label = policy["empty_spawn_cell_label"].as_str().unwrap();
            for cell in &before {
                assert!(!cell.contains("||") && cell.ends_with(label), "{cell}");
            }
            // An agent that joins gets its place.
            os.t(&format!("resize-window -t {head} -x 200 -y 60"))?;
            let agent = os.t(&format!(
                "split-window -d -v -P -F #{{pane_id}} -t {head} sleep 3600"
            ))?;
            for (key, value) in [("worker", &head[..]), ("slot", "1"), ("dynamic", "1")] {
                os.t(&format!("set -p -t {agent} @mios-workspace-{key} {value}"))?;
            }
            let laid = call(&os, "resize", "work", json!({"head": head}))?;
            assert_eq!(laid["layout"], "desktop");
            let workers = laid["workers"].as_array().unwrap();
            assert!(
                workers.contains(&json!(agent)) && workers.len() == before.len() + 1,
                "{laid}"
            );
            os.t("kill-session -t =work")?;
            open(&os, "work").map(|_| ())
        },
    ),
    ("a server without a session gets one", || {
        let os = plain(200, 60)?;
        os.t("set -s exit-empty off")?;
        let socket = os.t("display -p #{socket_path}")?;
        os.t("kill-session -t =main")?;
        assert!(os.t("list-panes -a").is_err());
        call(&os, "open", "fresh", json!({"socket": socket}))?;
        assert_eq!(
            os.sessions()?
                .iter()
                .filter(|name| *name == "fresh")
                .count(),
            1
        );
        Ok(())
    }),
    (
        "four terminals that open the same missing session share it",
        || {
            let os = plain(200, 60)?;
            std::thread::scope(|scope| {
                let open = || open(&os, "shared").map_err(|e| e.to_string());
                let all: Vec<_> = (0..4).map(|_| scope.spawn(open)).collect();
                let heads: Result<BTreeSet<String>, String> =
                    all.into_iter().map(|one| one.join().unwrap()).collect();
                assert_eq!(heads?.len(), 1, "one workspace for all");
                Ok(())
            })
        },
    ),
    (
        "a dead or unknown pane is not laid out and is no error",
        || {
            let os = plain(200, 60)?;
            let head = open(&os, "work")?;
            os.t(&format!("kill-pane -t {head}"))?;
            for pane in [&head, "%999999", "%123456", "%000000", "%987654"] {
                assert_eq!(
                    call(&os, "resize", "work", json!({"head": pane}))?,
                    json!({"managed": false})
                );
            }
            let socket = os.t("display -p #{socket_path}")?;
            let hook = ["--workspace-resize", "%999999", &socket];
            os.run("mios-mcp-server").args(hook).ok().map(|_| ())
        },
    ),
    (
        "only an existing folder with a full path is accepted",
        || {
            let os = plain(200, 60)?;
            let before = os.t("list-panes -a -F #{pane_id}")?;
            for bad in [&os.at("missing")[..], "relative/path", "/etc/passwd"] {
                let run = request(&os, "open", "work", json!({"directory": bad}));
                run.refused("workspace directory must be an existing absolute path")?;
            }
            assert_eq!(os.t("list-panes -a -F #{pane_id}")?, before);
            Ok(())
        },
    ),
    (
        "a floating pane stays floating when the workspace is laid out",
        || {
            let os = plain(200, 60)?;
            let float = |over: &str| {
                let size = "-x 40 -y 10 -X 5 -Y 5";
                os.t(&format!(
                    "new-pane -d -P -F #{{pane_id}} -t {over} {size} -- sleep 3600"
                ))
            };
            // Up to tmux 3.7 any layout made a floating pane a tiled one, so the workspace must not apply one over it.
            os.t("split-window -d -t main sleep 3600")?;
            let probe = float("main")?;
            os.t("select-layout -t main tiled")?;
            let version = os.ask("main", "#{version}")?;
            let old = version.starts_with("3.7");
            assert_eq!(
                os.ask(&probe, "#{pane_floating_flag}")?,
                if old { "0" } else { "1" }
            );
            let head = open(&os, "work")?;
            os.t(&format!("resize-window -t {head} -x 200 -y 60"))?;
            let kept = float(&head)?;
            call(&os, "resize", "work", json!({"head": head}))?;
            assert_eq!(os.ask(&kept, "#{pane_floating_flag}")?, "1");
            Ok(())
        },
    ),
    (
        "keys that would break a managed workspace refuse there",
        || {
            let os = plain(200, 60)?;
            let head = open(&os, "work")?;
            let keys = repo().join("usr/share/mios/tmux/mios-keys.tmux.conf");
            os.tmux(&["source-file", keys.to_str().unwrap()])?;
            assert_eq!(os.ask(&head, "#{E:@mios-managed-pane}")?, "1");
            assert_eq!(os.ask("main", "#{E:@mios-managed-pane}")?, "0");
            let refusal = setting(&["keybindings", "tmux", "managed_refusal_message"]);
            let refusal = refusal.as_str().unwrap().split(':').next().unwrap();
            let all = os.t("list-keys -T prefix")?;
            for key in ["F", "!", "{", "}"] {
                let bound = |line: &&str| {
                    let named = line.split_whitespace().nth(3).unwrap_or_default();
                    named.trim_start_matches('\\') == key
                };
                let line = all.lines().find(bound).unwrap_or_default();
                has(line, &[refusal]).map_err(|e| format!("prefix {key}: {e} in {line:?}"))?;
            }
            Ok(())
        },
    ),
    (
        "agents fill the grid and never move chat, monitor or metrics",
        grid_fills,
    ),
    (
        "more agents than fit are paged, not shrunk or restarted",
        grid_pages,
    ),
    (
        "the full agents view opens and closes, and an unknown view changes nothing",
        grid_views,
    ),
    (
        "a flood of resizes runs few layout jobs, ends, and leaves the right layout",
        resize_flood,
    ),
    (
        "a terminal that changes size during every layout still gets its last one",
        resize_chase,
    ),
];
#[test]
fn workspace() {
    table(CASES);
}

/// The desktop workspace with stand-in agents, laid out by the same hooks and keys a user triggers.
struct Grid {
    os: Os,
    head: String,
    window: String,
    agents: Vec<String>,
}
impl Grid {
    fn new() -> Out<Grid> {
        let os = plain(192, 50)?;
        let head = os.ask("main", "#{pane_id}")?;
        let window = os.ask("main", "#{window_id}")?;
        let grid = Grid {
            os,
            head,
            window,
            agents: Vec::new(),
        };
        grid.relay("--workspace-hook ensure")?;
        Ok(grid)
    }
    fn relay(&self, args: &str) -> Check {
        let line = format!(
            "TMUX_PANE={} {} {args}",
            self.head,
            self.os.at("bin/mios-agent-relay")
        );
        self.os
            .tmux(&["run-shell", "-t", &self.head, &line])
            .map(|_| ())
    }
    fn add(&mut self, count: usize) -> Check {
        for _ in 0..count {
            let number = self.agents.len() + 1;
            // Agents wait in the workspace's hidden session until the grid shows them.
            let hidden = format!("mios-workspace-{}:", self.head.trim_start_matches('%'));
            let args = [
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-t",
                &hidden,
                "exec sleep 3600",
            ];
            let pane = self.os.tmux(&args)?;
            for (key, value) in [
                ("@mios-workspace-worker", self.head.clone()),
                ("@mios-workspace-slot", (number + 1).to_string()),
                ("@mios-mcp-owner", format!("w{number}")),
            ] {
                self.os.t(&format!("set -p -t {pane} {key} {value}"))?;
            }
            self.agents.push(pane);
        }
        self.relay("--workspace-view auto")
    }
    fn option(&self, name: &str) -> Out<String> {
        self.os
            .ask(&self.window, &format!("#{{@mios-workspace-{name}}}"))
    }
    /// Pane, then left, top, width and height, of all that is visible.
    fn panes(&self) -> Out<Vec<(String, [i64; 4])>> {
        let format = "#{pane_id} #{pane_left} #{pane_top} #{pane_width} #{pane_height}";
        let rows = self.os.panes(&self.window, format)?;
        let row = |row: &String| {
            let mut fields = row.split(' ');
            let pane = fields.next().unwrap().to_string();
            (
                pane,
                std::array::from_fn(|_| fields.next().unwrap().parse().unwrap()),
            )
        };
        Ok(rows.iter().map(row).collect())
    }
    /// The three panes that must never move.
    fn fixed(&self) -> Out<Vec<(String, [i64; 4])>> {
        let mut panes = self.panes()?;
        let ids = [
            self.head.clone(),
            self.option("observer")?,
            self.option("resource")?,
        ];
        panes.retain(|(pane, _)| ids.contains(pane));
        assert_eq!(panes.len(), 3, "{ids:?} are not all visible");
        Ok(panes)
    }
    fn shown(&self) -> Out<Vec<(String, [i64; 4])>> {
        let mut panes = self.panes()?;
        panes.retain(|(pane, _)| self.agents.contains(pane));
        Ok(panes)
    }
    fn shown_ids(&self) -> Out<BTreeSet<String>> {
        Ok(self.shown()?.into_iter().map(|(pane, _)| pane).collect())
    }
    /// Every agent on this page is large enough to read.
    fn readable(&self) -> Check {
        let least = (
            workspace_setting("worker_min_columns"),
            workspace_setting("worker_min_rows"),
        );
        for (pane, [_, _, width, height]) in self.shown()? {
            assert!(
                width >= least.0 && height >= least.1,
                "{pane} is {width}x{height}"
            );
        }
        Ok(())
    }
}

fn grid_fills() -> Check {
    let mut grid = Grid::new()?;
    let before = grid.fixed()?;
    for more in [1, 3] {
        grid.add(more)?;
        assert_eq!(grid.shown_ids()?, grid.agents.iter().cloned().collect());
        assert_eq!(grid.panes()?.len(), 3 + grid.agents.len());
        assert_eq!(grid.fixed()?, before);
        grid.readable()?;
    }
    Ok(())
}

fn grid_pages() -> Check {
    let mut grid = Grid::new()?;
    let before = grid.fixed()?;
    grid.add(MOST + 1)?;
    let first = grid.shown_ids()?;
    assert!(
        !first.is_empty() && first.len() <= MOST,
        "{} shown",
        first.len()
    );
    assert_eq!(grid.fixed()?, before);
    grid.readable()?;
    let processes = || -> Out<Vec<String>> {
        let all = grid.agents.iter();
        all.map(|pane| grid.os.ask(pane, "#{pane_pid}")).collect()
    };
    let started = processes()?;
    grid.relay("--workspace-view page-down")?;
    let second = grid.shown_ids()?;
    let last = grid.agents.last().unwrap();
    assert!(second != first && second.contains(last), "{second:?}");
    assert_eq!(grid.os.ask(last, "#{pane_active}")?, "1");
    assert_eq!(grid.fixed()?, before);
    grid.relay("--workspace-view page-up")?;
    assert_eq!(grid.shown_ids()?, first);
    assert_eq!(grid.fixed()?, before);
    assert_eq!(processes()?, started);
    Ok(())
}

fn grid_views() -> Check {
    let mut grid = Grid::new()?;
    let before = grid.fixed()?;
    grid.add(4)?;
    assert_eq!(grid.option("layout")?, "desktop");
    grid.relay("--workspace-view toggle-workers")?;
    let layout = grid.option("layout")?;
    assert!(layout.starts_with("workers_"), "{layout}");
    assert_eq!(grid.shown_ids()?.len(), 4);
    grid.relay("--workspace-view toggle-workers")?;
    assert_eq!(grid.option("layout")?, "desktop");
    assert_eq!(grid.fixed()?, before);

    let state = || {
        Ok::<_, Box<dyn std::error::Error>>((
            grid.panes()?,
            grid.option("layout")?,
            grid.option("active")?,
        ))
    };
    let now = state()?;
    grid.relay("--workspace-view page-sideways")?;
    assert_eq!(state()?, now);
    let log = fs::read_to_string(grid.os.at("run/mios-workspace-hook/hook.log"))?;
    has(&log, &["invalid workspace view value"])?;
    let outside = grid.os.run("mios-agent-relay");
    let outside = outside.args(["--workspace-view", "page-down"]).done()?;
    assert_eq!(
        (outside.code, &outside.out[..], &outside.err[..]),
        (0, "", "")
    );
    Ok(())
}

fn resize_flood() -> Check {
    need(&["mios-gen", "mios-unit-gen", "mios-agent-relay"])?;
    let os = Os::new(HOST)?;
    let bin = os.dir.path().join("bin");
    // Every start and end of a layout job is written down.
    for name in ["mios-agent-relay", "mios-mcp-server"] {
        let real = fs::read_to_string(bin.join(name))?.replace("exec ", "");
        let real = real.trim_start_matches("#!/bin/sh\n");
        let log = os.at("jobs");
        let script = format!("#!/bin/sh\necho \"+ {name} $*\" >> {log}\n{real}code=$?\necho \"- {name} $*\" >> {log}\nexit $code\n");
        stand_in(&bin, name, &script);
    }
    let counts = || {
        let log = fs::read_to_string(os.at("jobs")).unwrap_or_default();
        let (mut now, mut most, mut all) = (0, 0, 0);
        for line in log.lines().filter(|line| line.contains(" --workspace")) {
            assert!(line.contains("mios-agent-relay --workspace-hook"), "{line}");
            now += if line.starts_with('+') { 1 } else { -1 };
            all += i32::from(line.starts_with('+'));
            most = most.max(now);
        }
        (now, most, all)
    };
    os.serve(200, 50)?;
    os.t(&format!("set -g default-shell {}", os.at("bin/pane-shell")))?;
    os.look(200, 50)?;
    let sizes = [
        (200, 50),
        (120, 40),
        (80, 24),
        (160, 48),
        (100, 30),
        (220, 60),
    ];
    for (x, y) in sizes.iter().cycle().take(60) {
        os.resize(*x, *y)?;
        pause(50);
    }
    os.resize(160, 48)?;
    settled(&os, "160x", || counts().0 == 0).map_err(|e| format!("{e}, jobs {:?}", counts()))?;
    let (_, most, all) = counts();
    assert!(all > 0 && most <= 24, "{all} jobs, {most} at once");
    Ok(())
}

/// Waits until the layout fits a window this wide and, for a while, stays so and `quiet`.
fn settled(os: &Os, width: &str, quiet: impl Fn() -> bool) -> Check {
    let (mut calm, mut seen) = (0, String::new());
    until("the layout fits the last size", || {
        seen = os.ask(
            "main",
            "#{window_width}x#{window_height}|#{@mios-workspace-applied}|#{@mios-workspace-head}",
        )?;
        let state: Vec<&str> = seen.split('|').collect();
        let fits = state[0].starts_with(width) && state[0] == state[1] && state[2].starts_with('%');
        calm = if fits && quiet() { calm + 1 } else { 0 };
        Ok(calm > 12)
    })
    .map_err(|e| {
        let log = fs::read_to_string(os.at("run/mios-workspace-hook/hook.log"));
        format!("{e}: {seen}\n{}", log.unwrap_or_default()).into()
    })
}

fn resize_chase() -> Check {
    need(&["mios-gen", "mios-unit-gen", "mios-agent-relay"])?;
    let os = Os::new(HOST)?;
    os.serve(200, 50)?;
    os.t(&format!("set -g default-shell {}", os.at("bin/pane-shell")))?;
    os.look(200, 50)?;
    settled(&os, "200x", || true)?;
    // From here on a new size arrives at the end of each of the first five layouts, just before the job checks its work.
    let tmux = os.dir.path().join("bin/tmux");
    let real = fs::canonicalize(&tmux)?.display().to_string();
    fs::remove_file(&tmux)?;
    let sizes = os.at("sizes");
    write(Path::new(&sizes), "");
    let script = format!(
        r#"#!/bin/sh
case "$*" in *"@mios-workspace-viewport "[0-9]*)
    n=$(wc -c < {sizes})
    if [ "$n" -lt 5 ]; then
        printf x >> {sizes}
        {real} -L {OUTER} resize-window -t =v:view -x $((150 + n)) -y 45
        sleep 0.5
    fi ;;
esac
exec {real} "$@"
"#
    );
    stand_in(&os.dir.path().join("bin"), "tmux", &script);
    os.resize(180, 50)?;
    settled(&os, "154x", || true)
}
