// AI-hint: Tests of the Portal status view over planted work trees, snapshots and stub programs; the expected values are the Python view's.
// AI-related: src/mios-rs/mios-agent-pipe/src/portal_status.rs, usr/lib/mios/schemas/portal_status.schema.json
use super::*;
use crate::routing::portal_glass::tests::node;
use std::{
    fs::{create_dir_all, read_to_string, set_permissions, write, Permissions},
    os::unix::fs::symlink,
};

const NOW: i64 = 1_800_000_000;
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const RELAY: &str = "/home/operator/.local/state/mios/agent-relay";

/// A work tree, a snapshot folder and an empty PATH folder, with the snapshots owned by whoever runs the test.
struct Tree {
    dir: tempfile::TempDir,
    uid: u32,
    toml: String,
}

impl Tree {
    fn new() -> Tree {
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        for folder in ["repo/.git/refs/heads", "repo/.devloop", "status", "bin"] {
            create_dir_all(dir.path().join(folder)).unwrap();
        }
        let accounts = read_to_string("/etc/passwd").unwrap();
        let me = accounts
            .lines()
            .find(|l| l.split(':').nth(2) == Some(&uid.to_string()));
        let me = me.and_then(|line| line.split(':').next()).unwrap();
        let at = |path: &str| dir.path().join(path).display().to_string();
        let toml = portal_spec::tests::VENDOR
            .replace("/run/mios/status\"", &format!("{}\"", at("status")))
            .replace(
                "repo_root = \"/\"",
                &format!("repo_root = \"{}\"", at("repo")),
            );
        let toml = format!(
            "{toml}
[identity]
username = \"{me}\"
[tasks.store]
path = \"tasks.jsonl\"
doc = \"TASKS.md\"
[blades.zed]
load_ceil = 1.0
[blades.blade-a]
load_ceil = 1.0
[blades.unused]
[greenboot]
critical_services = [\"agent-pipe\", \"db\", \"bad name\"]
[greenboot.probe.agent_pipe]
unit = \"agent.socket\"
"
        );
        let tree = Tree { dir, uid, toml };
        tree.put("repo/.git/HEAD", "ref: refs/heads/main\n");
        tree.put("repo/.git/refs/heads/main", SHA);
        tree.put(&tree.agents(), &frame(NOW).to_string());
        let bootc =
            json!({"state": "booted", "booted_image": "/home/me/image", "extra": "private"});
        let spec = json!({"schema": SPEC_SCHEMA, "ts": NOW - 200, "git_dirty": 2, "bootc": bootc});
        tree.put("status/spec.json", &spec.to_string());
        tree
    }
    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }
    fn agents(&self) -> String {
        format!("status/agents-{}.json", self.uid)
    }
    fn put(&self, path: &str, text: &str) {
        write(self.at(path), text).unwrap();
        self.mode(path, 0o640);
    }
    fn mode(&self, path: &str, mode: u32) {
        set_permissions(self.at(path), Permissions::from_mode(mode)).unwrap();
    }
    /// Another process writes it: a file this one has open for writing cannot run ("text file busy"), and any
    /// test that starts a program at that moment would keep it open.
    fn program(&self, name: &str, script: &str) {
        let script = format!("#!/bin/sh\n{script}");
        let write = r#"printf '%s\n' "$1" > "$0" && chmod 755 "$0""#;
        let done = Command::new("/bin/sh")
            .args(["-c", write])
            .arg(self.at("bin").join(name))
            .arg(script)
            .status();
        assert!(done.unwrap().success());
    }
    fn app(&self) -> Arc<App> {
        let path = self.at("bin").display().to_string();
        let app = App::for_test(&self.toml, &[("PATH", &path)]);
        app.preset(Board {
            spec_uid: self.uid.into(),
            held: Mutex::default(),
        });
        let script = read_to_string(repo().join("usr/share/mios/portal/status.js"));
        app.preset(Script(script.unwrap()));
        app
    }
    /// The only place in these settings that holds `from` gets `to`.
    fn set(&mut self, from: &str, to: &str) {
        assert_eq!(self.toml.matches(from).count(), 1, "{from}");
        self.toml = self.toml.replace(from, to);
    }
    fn body(&self) -> Value {
        let (body, _) = aggregate(&self.app(), &mut Held::default(), "blade-a", NOW);
        let schema = repo().join("usr/lib/mios/schemas/portal_status.schema.json");
        let schema: Value = serde_json::from_str(&read_to_string(schema).unwrap()).unwrap();
        if let Err(error) = jsonschema::validate(&schema["schema"], &body) {
            panic!("{error}: {body}");
        }
        body
    }
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn frame(ts: i64) -> Value {
    json!({"schema": AGENTS_SCHEMA, "ts": ts, "agents": [
        {"agent_id": "worker", "label": "W", "online": false, "pending": 0, "parent_agent_id": "head", "source": RELAY},
        {"agent_id": "head", "kind": "k", "online": true, "pending": 2, "node": "blade-a", "source": RELAY, "token": "private"},
        {"agent_id": "head", "source": RELAY},
        {"agent_id": "far", "online": true, "source": "peer-b/agent-relay"},
        {"agent_id": "cached", "online": true, "stale": true, "source": "peer-u/agent-relay"},
        {"agent_id": "ghost", "online": true, "node": "n", "source": "ghost/agent-relay"}],
        "subagents": [{"agent_id": "worker", "pane": "%1"},
            {"pane": "%7", "parent_pane": "%1", "role": "W1", "command": "private"}],
        "sources": [{"source": RELAY, "kind": "relay"},
            {"source": "tool", "kind": "mcp", "state": "unsupported"},
            {"source": "peer-b", "kind": "mcp", "state": "ready"},
            {"source": "peer-c", "kind": "mcp", "state": "pending"},
            {"source": "peer-u", "kind": "mcp", "state": "unavailable"},
            {"source": "peer-x", "kind": "mcp", "state": "partial"}]})
}

fn source<'a>(body: &'a Value, name: &str) -> (&'a str, &'a str) {
    let sources = rows(&body["sources"]).iter();
    let line = sources.clone().find(|line| line["name"] == name).unwrap();
    (
        line["state"].as_str().unwrap(),
        line["detail"].as_str().unwrap(),
    )
}

/// These columns of the rows, as JSON text.
fn each(table: &Value, keys: &str) -> String {
    let cut = |row: &Value| keys.split(' ').map(|key| row[key].clone()).collect();
    let cut: Vec<Value> = rows(table).iter().map(cut).collect();
    Value::from(cut).to_string()
}

/// The view over planted files, publishers and programs; the expected values are the Python view's.
#[test]
fn the_view_shows_what_can_be_trusted_and_says_what_cannot() {
    let tree = Tree::new();
    tree.program("systemctl", r"printf 'active\rodd\r\n'; exit 3");
    tree.program(
        "mios-task",
        r#"case "$1" in next) echo '[{"id":"task_9","number":9,"priority":"P0"},4]';; *) echo '{"overrides":3}'; exit 1;; esac"#,
    );
    let ledger = [
        r#"{"id": "b", "status": "in_progress", "number": 3, "priority": "P2"}"#,
        r#"{"id": "a", "status": "in_progress", "priority": "P2"}"#,
        r#"{"id": "c", "status": "in_progress", "priority": "P10"}"#,
        r#"{"id": "d", "status": "in_progress", "number": 9, "priority": "P0"}"#,
        r#"{"id": "e", "status": "strange"}"#,
    ];
    tree.put("repo/tasks.jsonl", &(ledger.join("\n\n") + "\n\n"));
    tree.put("repo/.devloop/GOALS-x.md", "intro\r# X goal\n\n| ID | Condition |\n|--|--|\n| SC-1 | **First.** a \\| b | e |\u{2028}| SC-2 | |\n| SC-\u{663} | c |\n");
    tree.put("repo/.devloop/goal_state.json", r#"{"objective": "Ship", "criteria": [
        {"id": "1", "passed": false, "details": null}, {"id": "2", "passed": true, "details": "ok"}, 5], "non_goals": ["n", 5]}"#);
    let body = tree.body();
    let spec = format!(
        r#"[["blade-a",true,"stale","{SHA}","main",2,"booted","~/image",200,"9.8.7"],["zed",false,"unknown",null,null,null,"unknown",null,null,null],["peer-b",false,"unknown",null,null,null,"unknown",null,null,null],["peer-u",false,"unknown",null,null,null,"unknown",null,null,null]]"#
    );
    for (at, keys, want) in [
        ("/agents/rows", "agent_id online node source parent_agent_id",
         r#"[["far",true,null,"peer-b",null],["head",true,"blade-a","local",null],["cached",null,null,"peer-u",null],["ghost",null,null,"unknown",null],["pane:%7",null,null,"local","pane:%1"],["worker",false,null,"local","head"]]"#),
        ("/agents/sources", "source presence",
         r#"[["local","local"],["peer-b","reachable"],["peer-u","unknown"],["peer-x","unknown"]]"#),
        ("/nodes", "name local state git_head git_branch git_dirty bootc_state booted_image spec_age_s mios_version", &spec),
        ("/goal/criteria", "id passed", r#"[["1",null],["2",true]]"#),
        ("/tasks/in_progress", "id", r#"[["d"],["b"],["a"],["c"]]"#),
        ("/tasks/ready", "id number", r#"[["task_9",9]]"#),
        ("/services", "name unit active", r#"[["agent-pipe","agent.socket","active"],["db","mios-db.service","unknown"]]"#),
    ] {
        assert_eq!(each(body.pointer(at).unwrap(), keys), want, "{at}");
    }
    for (at, want) in [
        ("/agents/state", json!("ok")),
        ("/agents/total", json!(5)),
        ("/agents/online", json!(2)),
        ("/agents/pending", json!(2)),
        ("/goal/non_goals", json!(["n"])),
        (
            "/goals",
            json!([{"path": ".devloop/GOALS-x.md", "title": "X goal", "conditions": [
            {"id": "SC-1", "condition": "First. a | b"}, {"id": "SC-\u{663}", "condition": "c"}]}]),
        ),
        ("/tasks/total", json!(5)),
        ("/tasks/overrides", json!(3)),
        ("/tasks/by_status/other", json!(1)),
    ] {
        assert_eq!(body.pointer(at), Some(&want), "{at}");
    }
    for (name, state) in [
        ("spec", ("stale", D_STALE)),
        ("tasks", ("ok", D_READ)),
        ("services", ("ok", D_READ)),
    ] {
        assert_eq!(source(&body, name), state, "{name}");
    }
    for hidden in ["private", "/home/"] {
        assert!(!body.to_string().contains(hidden), "{hidden}");
    }

    // Snapshots of agents that cannot be trusted.
    type Spoil = fn(&Tree, &str);
    let cases: [(&str, Spoil, &str, &str); 9] = [
        (
            "anyone writes",
            |t, own| t.mode(own, 0o646),
            "refused",
            D_WORLD,
        ),
        (
            "a group writes",
            |t, own| t.mode(own, 0o660),
            "refused",
            D_GROUP,
        ),
        (
            "another owner",
            |t, own| std::fs::rename(t.at(own), t.at("status/agents-9999999999.json")).unwrap(),
            "refused",
            D_OWNER,
        ),
        (
            "a link",
            |t, own| {
                std::fs::rename(t.at(own), t.at("real")).unwrap();
                symlink(t.at("real"), t.at(own)).unwrap();
            },
            "refused",
            D_NOT_FILE,
        ),
        (
            "too long",
            |t, own| t.put(own, &" ".repeat(4194305)),
            "refused",
            D_OVERSIZE,
        ),
        (
            "no JSON",
            |t, own| t.put(own, "{no"),
            "corrupt",
            D_UNREADABLE,
        ),
        (
            "another schema",
            |t, own| t.put(own, r#"{"ts": 1.5}"#),
            "corrupt",
            D_SCHEMA,
        ),
        (
            "old",
            |t, own| t.put(own, &frame(NOW - 121).to_string()),
            "stale",
            D_STALE,
        ),
        (
            "a squatter",
            |t, own| {
                symlink(
                    "none",
                    t.at(&own.replace(".json", "-0123456789abcdef.json")),
                )
                .unwrap()
            },
            "ok",
            D_SQUAT,
        ),
    ];
    for (case, spoil, state, detail) in cases {
        let tree = Tree::new();
        spoil(&tree, &tree.agents());
        let body = tree.body();
        let agents = &body["agents"];
        assert_eq!(source(&body, "agents"), (state, detail), "{case}");
        assert_eq!(agents["state"], state, "{case}");
        let shown = matches!(state, "ok" | "stale");
        assert_eq!(!rows(&agents["rows"]).is_empty(), shown, "{case}");
        if state == "stale" {
            let kept = ["online", "total", "age_s"].map(|key| agents[key].clone());
            assert_eq!(json!(kept), json!([0, 5, 121]), "{case}");
        }
    }
    // Another user's spec.json says nothing about this machine.
    let tree = Tree::new();
    let app = App::for_test(&tree.toml, &[]);
    app.preset(Board {
        spec_uid: u64::from(tree.uid) + 1,
        held: Mutex::default(),
    });
    let (body, _) = aggregate(&app, &mut Held::default(), "blade-a", NOW);
    assert_eq!(source(&body, "spec"), ("refused", D_OWNER));
    let node = &body["nodes"][0];
    assert_eq!(
        (&node["bootc_state"], &node["state"]),
        (&json!("unknown"), &json!("unknown")),
        "another user's spec.json"
    );

    // A publisher that is not trusted invents no peers.
    let frames = [Frame {
        uid: 7,
        doc: frame(NOW),
        dead: false,
    }];
    let seen = project_agents(&frames, 2, &HashSet::from([0]));
    assert!(seen.contributors.is_empty());
    let view = &seen.view;
    assert_eq!(
        view["sources"],
        json!([{"source": "local", "presence": "local"}])
    );
    assert_eq!(
        each(&view["rows"], "agent_id online node source"),
        r#"[["cached",null,null,"unknown"],["far",null,null,"unknown"]]"#
    );
    assert_eq!((&view["total"], &view["online"]), (&json!(5), &json!(0)));

    // Two publishers have an agent of the same id; the flags of the one that stopped count for nothing.
    let frames = [(0, NOW, false), (7, NOW - 7200, true)].map(|(uid, ts, dead)| Frame {
        uid,
        doc: frame(ts),
        dead,
    });
    let both = project_agents(&frames, 99, &HashSet::from([0, 7])).view;
    let heads = rows(&both["rows"])
        .iter()
        .filter(|row| row["agent_id"] == "head");
    let heads: Vec<_> = heads.map(|row| &row["online"]).collect();
    assert_eq!(heads, [&json!(true), &Value::Null], "two publishers");
    assert_eq!((&both["total"], &both["online"]), (&json!(10), &json!(2)));
    let tree = Tree::new();
    let other = tree.at("status/agents-65534.json");
    tree.put("status/agents-65534.json", &frame(NOW - 7200).to_string());
    if std::os::unix::fs::chown(&other, Some(65534), None).is_err() {
        eprintln!("skipped: only root plants another account's snapshot");
    } else {
        let body = tree.body();
        assert_eq!(source(&body, "agents"), ("stale", D_PARTIAL), "one stopped");
        let agents = &body["agents"];
        assert_eq!(
            (&agents["age_s"], &agents["online"]),
            (&json!(7200), &json!(2))
        );
    }

    // The rows are capped, those online first; the totals are not.
    let mut many = frame(NOW);
    for n in 0..20 {
        let id = format!("extra-{n:02}");
        let row = json!({"agent_id": id, "label": id, "online": n % 2 == 0, "source": RELAY});
        many["agents"].as_array_mut().unwrap().push(row);
    }
    let mut tree = Tree::new();
    tree.put(&tree.agents(), &many.to_string());
    let capped = tree.body();
    tree.set("agent_rows = 12", "agent_rows = 40");
    let wide = tree.body();
    for (body, shown) in [(&capped, 12), (&wide, 26)] {
        let agents = &body["agents"];
        let found = rows(&agents["rows"]);
        assert_eq!(found.len(), shown, "rows of {shown}");
        assert!(found[..12].iter().all(|row| row["online"] == true));
        let totals = (&agents["total"], &agents["online"]);
        assert_eq!(totals, (&json!(25), &json!(12)), "totals of {shown}");
    }

    // Missing sources and settings.
    let mut tree = Tree::new();
    tree.program("systemctl", "echo 'Failed to connect to bus' >&2; exit 1");
    let body = tree.body();
    let silent = source(&body, "services");
    assert_eq!(silent, ("unavailable", D_NO_SYSTEMCTL), "no bus");
    let active = r#"[["unknown"],["unknown"]]"#;
    assert_eq!(each(&body["services"], "active"), active, "no bus");
    let folder = tree.at("status").display().to_string();
    let shipped = tree.toml.clone();
    tree.set(&folder, &format!("{folder}-missing"));
    let body = tree.body();
    for name in ["agents", "spec"] {
        assert_eq!(source(&body, name), ("absent", D_NO_SNAPSHOT), "{name}");
    }
    assert_eq!(body["agents"]["state"], "absent");
    tree.toml = shipped;
    tree.program("systemctl", "echo active");
    // The tool's answer is text already, where a byte order mark is an error.
    tree.program("mios-task", r#"printf '\357\273\277{"overrides":3}'"#);
    tree.put("repo/tasks.jsonl", "bad\n");
    let body = tree.body();
    for (name, state) in [
        ("services", ("unavailable", D_NO_SYSTEMCTL)),
        ("goal", ("absent", D_NO_GOAL)),
        ("goals", ("absent", D_NO_DOCS)),
        ("tasks", ("corrupt", D_INVALID)),
    ] {
        assert_eq!(source(&body, name), state, "{name}");
    }
    assert_eq!(body["tasks"]["overrides"], Value::Null);
    assert_eq!(body["goal"], Value::Null, "no goal");
    // A bad line of the ledger is counted and the others are kept, also without the task tool.
    std::fs::remove_file(tree.at("bin/mios-task")).unwrap();
    tree.put("repo/tasks.jsonl", &(ledger.join("\n") + "\nnot json\n"));
    let body = tree.body();
    assert_eq!(source(&body, "tasks"), ("ok", D_INVALID), "a bad line");
    let tasks = ["invalid_lines", "total", "ready", "overrides"].map(|key| &body["tasks"][key]);
    assert_eq!(json!(tasks), json!([1, 5, [], null]), "a bad line");
    std::fs::remove_file(tree.at("repo/tasks.jsonl")).unwrap();
    symlink("tasks.jsonl", tree.at("repo/tasks.jsonl")).unwrap();
    assert_eq!(
        source(&tree.body(), "tasks"),
        ("unavailable", D_FAILED),
        "a link to itself"
    );
    let shipped = tree.toml.clone();
    for (row, from, to) in [
        (
            "refresh_s of 0",
            "refresh_s = 15\ncache_s",
            "refresh_s = 0\ncache_s",
        ),
        ("no [portal.status]", "[portal.status]", "[portal.other]"),
    ] {
        tree.toml = shipped.clone();
        tree.set(from, to);
        let body = tree.body();
        assert_eq!(
            (&body["refresh_s"], &body["nodes"]),
            (&json!(0), &json!([])),
            "{row}"
        );
        for name in SOURCES {
            let line = source(&body, name);
            assert_eq!(line, ("unavailable", D_CONFIG), "{row}: {name}");
        }
        assert_eq!(poll_s(&tree.app()), 0, "{row}");
    }
}

/// A page without a browser that mounts the served script; each answer is one poll.
const PAGE: &str = r#"
const { js, answers, now } = JSON.parse(require('fs').readFileSync(0, 'utf8'));
const seen = { fetch: [], timers: [], html: [], steps: [] };
let pending = null, shown = false;
function node(tag) {
  let own = '';
  const children = [];
  return { tag, children, style: {}, appendChild(c) { children.push(c); return c; },
    get textContent() { return own + children.map((c) => c.textContent).join(''); },
    set textContent(v) { own = String(v); children.length = 0; },
    set innerHTML(v) { seen.html.push(String(v)); } };
}
const [grid, note, ver] = ['div', 'span', 'sup'].map(node);
class Clock extends Date { static now() { return now * 1000; } }
const page = { Date: Clock, document: { hidden: false, createElement: node, addEventListener() {} },
  setTimeout(f, ms) { seen.timers.push(ms / 1000); pending = f; return 1; }, clearTimeout() {},
  async fetch(...asked) {
    const answer = answers[seen.fetch.length];
    seen.fetch.push(asked);
    if (!answer) throw new Error('offline');
    return { ok: answer.object !== undefined, json: async () => answer };
  } };
page.window = page;
require('vm').runInNewContext(js, page);
const settle = async () => { for (let i = 0; i < 3; i++) await new Promise((r) => setImmediate(r)); };
(async () => {
  page.MiosStatus.mount({ grid, note, ver, reveal: () => { shown = true; } });
  for (;;) {
    await settle();
    seen.steps.push({ shown, text: grid.textContent, ver: ver.textContent, note: note.textContent, opacity: grid.style.opacity || '' });
    if (seen.fetch.length >= answers.length || !pending) break;
    const next = pending;
    pending = null;
    next();
  }
  process.stdout.write(JSON.stringify(seen));
})();
"#;

/// What the page shows and asks for, over the view's own answers.
fn the_page_shows_the_view(js: &str) {
    let mut tree = Tree::new();
    let mut hostile = frame(NOW);
    hostile["agents"][1]["label"] = "<img src=x onerror=1>".into();
    tree.put(&tree.agents(), &hostile.to_string());
    let criteria = r#"{"objective": "Ship", "criteria": [{"id": "C-01", "passed": false, "description": "gate"}, {"id": "C-02", "passed": true, "details": "ok", "description": "clean"},
        {"id": "C-03", "passed": false, "details": "exit code 1", "description": "lint"}]}"#;
    tree.put("repo/.devloop/goal_state.json", criteria);
    let good = tree.body();
    let failed = degraded(NOW, "blade-a", D_FAILED, 15);
    let config = degraded(NOW, "blade-a", D_CONFIG, 0);
    let mut old = good.clone();
    old["ts"] = json!(NOW - 1200);
    let none = Value::Null;
    let bad = json!({"error": "bad gateway"}); // an answer that is no success
    let since = |marked: bool| ["", "stale since"][usize::from(marked)];
    let unserved = app_script(&tree);
    // Each poll: what the page then shows, whether it is marked stale, and a part of its text.
    type Poll<'a> = (&'a Value, bool, bool, &'a str);
    #[rustfmt::skip]
    let cases: [(&str, &str, Vec<Poll>, Vec<u32>); 7] = [
        ("a good answer", js, vec![(&good, true, false, "<img src=x onerror=1>")], vec![15]),
        ("a failed poll after a good one", js,
         vec![(&good, true, false, ""), (&bad, true, true, ""), (&good, true, false, "")], vec![15; 3]),
        ("a first poll that fails", js,
         vec![(&none, false, false, ""), (&bad, false, false, ""), (&none, false, false, ""), (&none, false, false, ""),
              (&none, false, false, ""), (&none, false, false, ""), (&good, true, false, "")], vec![1, 2, 4, 8, 15, 15, 15]),
        ("a script without the server's cadence", &unserved, vec![(&none, false, false, "")], vec![]),
        ("a failed aggregate", js,
         vec![(&failed, true, false, "collector failed"), (&good, true, false, "")], vec![15; 2]),
        ("a configuration error", js, vec![(&config, true, false, D_CONFIG)], vec![]),
        ("an old answer", js, vec![(&old, true, true, "")], vec![15]),
    ];
    for (case, js, polls, timers) in cases {
        let answers: Vec<_> = polls.iter().map(|poll| poll.0).collect();
        let input = json!({"js": js, "answers": answers, "now": NOW});
        let Some(seen) = node(PAGE, &input) else {
            return;
        };
        let ask = json!(["/portal/status", {"credentials": "same-origin", "cache": "no-store"}]);
        assert_eq!(seen["fetch"], json!(vec![ask; polls.len()]), "{case}");
        assert_eq!(
            seen["timers"],
            json!(timers),
            "{case}: seconds to the next poll"
        );
        assert_eq!(
            seen["html"],
            json!([]),
            "{case}: nothing is written as HTML"
        );
        assert_eq!(rows(&seen["steps"]).len(), polls.len(), "{case}");
        for (n, (step, (_, shown, stale, part))) in
            rows(&seen["steps"]).iter().zip(polls).enumerate()
        {
            let has = |key: &str, part: &str| step[key].as_str().unwrap().contains(part);
            assert_eq!(step["shown"], shown, "{case}, poll {n}");
            assert_eq!(
                step["opacity"],
                ["", "0.5"][usize::from(stale)],
                "{case}, poll {n}"
            );
            assert!(
                has("note", since(stale)) && (stale || !has("note", "stale")),
                "{case}, poll {n}: {step}"
            );
            assert!(has("text", part), "{case}, poll {n}: {step}");
            assert!(
                part == D_FAILED || !has("text", D_FAILED),
                "{case}, poll {n}: {step}"
            );
        }
        if case == "a good answer" {
            let step = &seen["steps"][0];
            assert_eq!(step["ver"], "9.8.7", "{case}");
            for (key, part) in [
                ("text", "C-01not evaluated · gate"),
                ("text", "C-02pass · clean"),
                ("text", "C-03fail · lint"),
                ("note", "blade-a"),
            ] {
                assert!(
                    step[key].as_str().unwrap().contains(part),
                    "{case}: {part}: {step}"
                );
            }
        }
    }
    // Every row it is given is drawn.
    for n in 0..20 {
        let row = json!({"agent_id": format!("extra-{n:02}"), "label": format!("Extra {n:02}"), "online": true, "source": RELAY});
        hostile["agents"].as_array_mut().unwrap().push(row);
    }
    tree.put(&tree.agents(), &hostile.to_string());
    tree.set("agent_rows = 12", "agent_rows = 40");
    let input = json!({"js": js, "answers": [tree.body()], "now": NOW});
    let seen = node(PAGE, &input).unwrap();
    let text = seen["steps"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Extra 00") && text.contains("Extra 19"),
        "{text}"
    );
}

fn app_script(tree: &Tree) -> String {
    tree.app().part::<Script>().0.clone()
}

/// (status, headers, body) of a route for these headers.
async fn ask(
    app: &Arc<App>,
    path: &str,
    headers: &[(&str, &str)],
) -> (u16, axum::http::HeaderMap, String) {
    let mut request = axum::http::Request::get(path).extension(crate::auth::Scope::default());
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(axum::body::Body::empty()).unwrap();
    let reply = tower::ServiceExt::oneshot(router().with_state(app.clone()), request).await;
    let (parts, body) = reply.unwrap().into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (
        parts.status.as_u16(),
        parts.headers,
        String::from_utf8(body.to_vec()).unwrap(),
    )
}

/// Whether `work` leaves the thread to others while something else holds the settings.
async fn leaves_the_thread<T>(
    app: &Arc<App>,
    work: impl std::future::Future<Output = T>,
) -> (bool, T) {
    let (held, holds) = tokio::sync::oneshot::channel();
    let part = app.part::<Ssot>();
    let holder = std::thread::spawn(move || {
        let _held = lock(&part.0);
        held.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(400));
    });
    holds.await.unwrap();
    let from = Instant::now();
    let other = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        from.elapsed() < Duration::from_millis(300)
    };
    let done = tokio::join!(other, work);
    assert!(
        from.elapsed() >= Duration::from_millis(300),
        "it did not need the settings"
    );
    holder.join().unwrap();
    done
}

async fn the_routes_answer_a_signed_in_person() {
    let mut tree = Tree::new();
    let app = tree.app();
    let cookie = format!(
        "mios_portal={}",
        crate::routing::portal::portal_make_token(&app, "op", None)
    );
    let own = [("cookie", cookie.as_str())];
    for path in ["/portal/status", "/portal/status.js"] {
        for headers in [&[][..], &[("cookie", "mios_portal=forged.0")]] {
            let (status, _, body) = ask(&app, path, headers).await;
            assert_eq!(
                (status, body.as_str()),
                (401, r#"{"error":"auth required"}"#),
                "{path}"
            );
        }
    }
    let (free, (status, headers, body)) =
        leaves_the_thread(&app, ask(&app, "/portal/status", &own)).await;
    assert!(free, "the view is built off the async threads");
    assert_eq!(
        (status, &headers[CACHE_CONTROL]),
        (200, &"no-store".parse().unwrap())
    );
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (&body["object"], &body["agents"]["total"]),
        (&json!("mios.portal.status"), &json!(5))
    );
    let (free, (status, headers, js)) =
        leaves_the_thread(&app, ask(&app, "/portal/status.js", &own)).await;
    assert!(free, "the cadence is read off the async threads");
    let kind = (status, &headers[CONTENT_TYPE]);
    assert_eq!(kind, (200, &"application/javascript".parse().unwrap()));
    assert!(js.contains("var RETRY_MAX_S=15;"));
    the_page_shows_the_view(&js);

    // A view that cannot be built keeps the cadence, so a page recovers; only broken settings stop it.
    let app = tree.app();
    let (free, body) = leaves_the_thread(&app, answer(&app, |_| panic!("planted"))).await;
    assert!(free, "a failed view is told off the async threads");
    assert_eq!(body["refresh_s"], 15, "a failed view");
    for name in SOURCES {
        let line = source(&body, name);
        assert_eq!(line, ("unavailable", D_FAILED), "a failed view: {name}");
    }
    assert_eq!(
        answer(&app, |_| "n".into()).await["agents"]["total"],
        5,
        "the next one"
    );
    tree.set("refresh_s = 15\ncache_s", "refresh_s = 0\ncache_s");
    let body = answer(&tree.app(), |_| panic!("planted")).await;
    assert_eq!(body["refresh_s"], 0, "failed, with broken settings");
}

/// The rows of the real task tool over this repository's own ledger.
fn the_task_tool_is_understood() {
    let path = std::env::var("PATH").unwrap();
    let app = App::for_test("", &[("PATH", &path)]);
    let source = std::env::var_os("MIOS_TOML_ROOT").map(PathBuf::from);
    let root = [Some(repo()), source].into_iter().flatten();
    let root = root.map(|root| root.join("tasks.jsonl"));
    let (Some(program), Some(ledger)) = (
        which(&app, "mios-task"),
        root.into_iter().find(|f| f.is_file()),
    ) else {
        eprintln!("skipped: no mios-task on PATH, or no ledger");
        return;
    };
    let root = ledger.parent().unwrap().to_str().unwrap();
    let mut cfg = portal_spec::cfg(&portal_spec::tests::vendor()).unwrap();
    (cfg.repo_root, cfg.task_rows) = (root.into(), 3);
    // The whole ledger can take a busy machine longer than the shipped limit; the limit has its own case.
    cfg.request_timeout_s = 30;
    let tool = task_tool(&app, &mut Held::default(), &cfg, (None, None));
    assert!((1..=3).contains(&tool.ready.len()), "{:?}", tool.ready);
    for row in &tool.ready {
        let keys: Vec<_> = row.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["id", "number", "title", "priority", "owner"],
            "{row}"
        );
        assert!(
            row["id"].as_str().is_some_and(|id| id.starts_with("task_")),
            "{row}"
        );
    }
    let report = output(
        &program,
        &["check", "--json", "--root", root],
        Duration::from_secs(30),
    );
    let report: Value = serde_json::from_str(&report.unwrap()).unwrap();
    let overrides = report["overrides"].as_i64();
    assert!(overrides.is_some(), "the tool counts overrides");
    assert_eq!(tool.overrides, overrides, "the tool's overrides");
}

const SETTINGS: &str = "MIOS_STATUS_TEST_SETTINGS";

/// In a process of its own, whose environment names the files: a changed layer and a new one are read again.
fn changed_settings_are_read_again(at: &Path) {
    let app = App::with_env(std::env::vars());
    for (file, version) in [
        ("vendor.toml", "1.0.0"),
        ("vendor.toml", "1.0.10"),
        ("user.toml", "2.0.0"),
    ] {
        write(
            at.join(file),
            format!("[meta]\nmios_version = \"{version}\"\n"),
        )
        .unwrap();
        assert_eq!(ssot(&app)["meta"]["mios_version"], version, "{file}");
    }
}

#[tokio::test]
async fn programs_files_and_patterns_are_read_as_in_python() {
    if let Some(at) = std::env::var_os(SETTINGS) {
        return changed_settings_are_read_again(Path::new(&at));
    }
    let place = tempfile::tempdir().unwrap();
    let mut again = Command::new(std::env::current_exe().unwrap());
    let name = "portal_status::tests::programs_files_and_patterns_are_read_as_in_python";
    again.args(["--exact", name]).env(SETTINGS, place.path());
    again
        .env("MIOS_DB_AUTHORITATIVE", "0")
        .env_remove("MIOS_TOML_ROOT");
    for (key, file) in [
        ("MIOS_VENDOR_TOML", "vendor.toml"),
        ("MIOS_VENDOR_TOML_D", "vendor.d"),
        ("MIOS_HOST_TOML", "host.toml"),
        ("MIOS_HOST_TOML_D", "host.d"),
        ("MIOS_USER_TOML", "user.toml"),
        ("MIOS_USER_TOML_D", "user.d"),
    ] {
        again.env(key, place.path().join(file));
    }
    let done = again.output().unwrap();
    let said = String::from_utf8_lossy(&done.stdout);
    assert!(said.contains(" 1 passed"), "settings read again: {said}");

    the_routes_answer_a_signed_in_person().await;
    the_task_tool_is_understood();

    // A program that hangs is cut off.
    let tree = Tree::new();
    let limit = Duration::from_millis(300);
    for (script, said) in [
        ("exec /bin/sleep 5", None),
        ("/bin/sleep 5; echo late", None),
        ("exec >&-; exec /bin/sleep 5", None),
        ("echo out; echo no >&2; exit 4", Some("out\n")),
    ] {
        tree.program("slow", script);
        let from = Instant::now();
        let text = output(&tree.at("bin/slow"), &[], limit);
        let took = from.elapsed();
        assert_eq!(text.as_deref(), said, "{script}");
        let cut = took >= limit && took < Duration::from_secs(3);
        assert!(said.is_some() || cut, "{script}: {took:?}");
    }

    // Answers and tool runs are used again until something changes.
    let log = tree.at("log");
    tree.program(
        "mios-task",
        &format!("echo run >> {}; echo '[]'", log.display()),
    );
    let (app, mut held) = (tree.app(), Held::default());
    for (case, file, text, runs) in [
        ("next and check", "repo/tasks.jsonl", "{}\n", 2),
        ("the same again", "log2", "", 2),
        ("another document", "repo/TASKS.md", "x", 4),
        ("another ledger", "repo/tasks.jsonl", "{}\n{}\n", 6),
    ] {
        tree.put(file, text);
        let (body, _) = aggregate(&app, &mut held, "n", NOW);
        let seen = read_to_string(&log).unwrap().lines().count();
        assert_eq!(seen, runs, "{case}");
        assert_eq!(
            body["tasks"]["total"],
            if runs == 6 { 2 } else { 1 },
            "{case}"
        );
    }
    let first = cached_status(&app, |_| "n".into());
    let second = cached_status(&app, |_| "other".into());
    assert!(Arc::ptr_eq(&first, &second));

    // The state of a work tree, without git.
    let head = |at: &str| git_head(&tree.at(at));
    let main = |sha: Option<&str>| (sha.map(str::to_owned), Some("main".to_owned()));
    assert_eq!(head("repo"), main(Some(SHA)));
    std::fs::remove_file(tree.at("repo/.git/refs/heads/main")).unwrap();
    assert_eq!(head("repo"), main(None));
    let packed = format!("# pack-refs\n{SHA} refs/heads/main\n");
    tree.put("repo/.git/packed-refs", &packed);
    assert_eq!(head("repo"), main(Some(SHA)), "packed");
    create_dir_all(tree.at("repo/.git/worktrees/w")).unwrap();
    create_dir_all(tree.at("w")).unwrap();
    tree.put("repo/.git/worktrees/w/HEAD", "ref: refs/heads/main\n");
    tree.put("repo/.git/worktrees/w/commondir", "../..\n");
    tree.put("w/.git", "gitdir: ../repo/.git/worktrees/w\n");
    assert_eq!(head("w"), main(Some(SHA)), "a linked work tree");
    for (text, want) in [
        (SHA, Some(SHA.to_owned())),
        ("ref: refs/heads/../../x", None),
        ("junk", None),
    ] {
        tree.put("repo/.git/HEAD", text);
        assert_eq!(head("repo"), (want, None), "{text}");
    }

    for (part, name, matches) in [
        ("GOALS*.md", "GOALS-x.md", true),
        ("GOALS*.md", "XGOALS.md", false),
        ("*", ".hidden", false),
        (".*", ".hidden", true),
        ("[!a-c]?", "dx", true),
        ("[!a-c]?", "bx", false),
        ("[]^]x", "^x", true),
        ("[<]", "<", true),
        ("a[", "a[", true),
        ("a.b", "axb", false),
    ] {
        assert_eq!(name_matches(part, name), matches, "{part} {name}");
    }
    assert_eq!(cells(r"| a | b \| c | |"), ["a", r"b \| c", ""]);
    tree.put("repo/.devloop/GOALS.md", "");
    let found = glob(&tree.at("repo"), "./.dev*//GOALS*");
    assert_eq!(found, [".devloop/GOALS.md"]);

    // Only the first mark takes the configured cadence.
    let script = "a;var RETRY_MAX_S=0;b;var RETRY_MAX_S=0;";
    let want = "a;var RETRY_MAX_S=15;b;var RETRY_MAX_S=0;";
    assert_eq!(status_js(script, 15), want);
}
