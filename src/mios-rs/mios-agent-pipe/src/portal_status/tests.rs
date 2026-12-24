// AI-hint: Tests of the Portal status view over planted work trees, snapshots and stub programs; the expected values are the Python view's.
// AI-related: src/mios-rs/mios-agent-pipe/src/portal_status.rs, usr/lib/mios/schemas/portal_status.schema.json
use super::*;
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
        app
    }
    fn body(&self) -> Value {
        let (body, _) = aggregate(&self.app(), &mut Held::default(), "blade-a", NOW);
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let schema = root.join("usr/lib/mios/schemas/portal_status.schema.json");
        let schema: Value = serde_json::from_str(&read_to_string(schema).unwrap()).unwrap();
        if let Err(error) = jsonschema::validate(&schema["schema"], &body) {
            panic!("{error}: {body}");
        }
        body
    }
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

fn each(rows: &Value, keys: &[&str]) -> Value {
    let cut = |row: &Value| keys.iter().map(|key| row[key].clone()).collect::<Value>();
    self::rows(rows).iter().map(cut).collect()
}

#[test]
fn a_planted_tree_reads_as_in_python() {
    let tree = Tree::new();
    tree.program("systemctl", r"printf 'active\rodd\r\n'; exit 3");
    tree.program(
        "mios-task",
        r#"case "$1" in next) echo '[{"id":"task_9","number":9,"priority":"P0"},4]';; *) echo '{"overrides":3}'; exit 1;; esac"#,
    );
    let ledger = [
        json!({"id": "b", "status": "in_progress", "number": 3, "priority": "P2"}),
        json!({"id": "a", "status": "in_progress", "priority": "P2"}),
        json!({"id": "c", "status": "in_progress", "priority": "P10"}),
        json!({"id": "d", "status": "in_progress", "number": 9, "priority": "P0"}),
        json!({"id": "e", "status": "strange"}),
    ];
    let ledger: String = ledger.iter().map(|row| format!("{row}\n\n")).collect();
    tree.put("repo/tasks.jsonl", &ledger);
    tree.put("repo/.devloop/GOALS-x.md", "intro\r# X goal\n\n| ID | Condition |\n|--|--|\n| SC-1 | **First.** a \\| b | e |\u{2028}| SC-2 | |\n| SC-\u{663} | c |\n");
    tree.put("repo/.devloop/goal_state.json", &json!({"objective": "Ship", "criteria": [
        {"id": "1", "passed": false, "details": null}, {"id": "2", "passed": true, "details": "ok"}, 5], "non_goals": ["n", 5]}).to_string());
    let body = tree.body();

    let agents = &body["agents"];
    assert_eq!(
        each(
            &agents["rows"],
            &["agent_id", "online", "node", "source", "parent_agent_id"]
        ),
        json!([
            ["far", true, null, "peer-b", null],
            ["head", true, "blade-a", "local", null],
            ["cached", null, null, "peer-u", null],
            ["ghost", null, null, "unknown", null],
            ["pane:%7", null, null, "local", "pane:%1"],
            ["worker", false, null, "local", "head"]
        ])
    );
    assert_eq!(
        each(&json!([agents]), &["state", "total", "online", "pending"]),
        json!([["ok", 5, 2, 2]])
    );
    assert_eq!(
        each(&agents["sources"], &["source", "presence"]),
        json!([
            ["local", "local"],
            ["peer-b", "reachable"],
            ["peer-u", "unknown"],
            ["peer-x", "unknown"]
        ])
    );
    assert!(!body.to_string().contains("private") && !body.to_string().contains("/home/"));

    assert_eq!(
        each(
            &body["nodes"],
            &[
                "name",
                "local",
                "state",
                "git_head",
                "git_branch",
                "git_dirty",
                "bootc_state",
                "booted_image",
                "spec_age_s",
                "mios_version"
            ]
        ),
        json!([
            ["blade-a", true, "stale", SHA, "main", 2, "booted", "~/image", 200, "9.8.7"],
            ["zed", false, "unknown", null, null, null, "unknown", null, null, null],
            ["peer-b", false, "unknown", null, null, null, "unknown", null, null, null],
            ["peer-u", false, "unknown", null, null, null, "unknown", null, null, null]
        ])
    );
    assert_eq!(
        each(&body["goal"]["criteria"], &["id", "passed"]),
        json!([["1", null], ["2", true]])
    );
    assert_eq!(body["goal"]["non_goals"], json!(["n"]));
    assert_eq!(
        body["goals"],
        json!([{"path": ".devloop/GOALS-x.md", "title": "X goal", "conditions": [
            {"id": "SC-1", "condition": "First. a | b"}, {"id": "SC-\u{663}", "condition": "c"}]}])
    );
    let tasks = &body["tasks"];
    assert_eq!(
        each(&tasks["in_progress"], &["id"]),
        json!([["d"], ["b"], ["a"], ["c"]])
    );
    assert_eq!(
        each(&tasks["ready"], &["id", "number"]),
        json!([["task_9", 9]])
    );
    assert_eq!(
        (
            &tasks["total"],
            &tasks["overrides"],
            &tasks["by_status"]["other"]
        ),
        (&json!(5), &json!(3), &json!(1))
    );
    assert_eq!(
        each(&body["services"], &["name", "unit", "active"]),
        json!([
            ["agent-pipe", "agent.socket", "active"],
            ["db", "mios-db.service", "unknown"]
        ])
    );
    assert_eq!(source(&body, "spec"), ("stale", D_STALE));
    assert_eq!(source(&body, "tasks"), ("ok", D_READ));
    assert_eq!(source(&body, "services"), ("ok", D_READ));
}

#[test]
fn snapshots_that_cannot_be_trusted_are_refused() {
    type Spoil = fn(&Tree);
    let cases: [(Spoil, &str, &str); 9] = [
        (|t| t.mode(&t.agents(), 0o646), "refused", D_WORLD),
        (|t| t.mode(&t.agents(), 0o660), "refused", D_GROUP),
        (
            |t| std::fs::rename(t.at(&t.agents()), t.at("status/agents-9999999999.json")).unwrap(),
            "refused",
            D_OWNER,
        ),
        (
            |t| {
                std::fs::rename(t.at(&t.agents()), t.at("real")).unwrap();
                symlink(t.at("real"), t.at(&t.agents())).unwrap();
            },
            "refused",
            D_NOT_FILE,
        ),
        (
            |t| t.put(&t.agents(), &" ".repeat(4194305)),
            "refused",
            D_OVERSIZE,
        ),
        (|t| t.put(&t.agents(), "{no"), "corrupt", D_UNREADABLE),
        (
            |t| t.put(&t.agents(), r#"{"ts": 1.5}"#),
            "corrupt",
            D_SCHEMA,
        ),
        (
            |t| t.put(&t.agents(), &frame(NOW - 121).to_string()),
            "stale",
            D_STALE,
        ),
        (
            |t| {
                symlink(
                    "none",
                    t.at(&t.agents().replace(".json", "-0123456789abcdef.json")),
                )
                .unwrap()
            },
            "ok",
            D_SQUAT,
        ),
    ];
    for (spoil, state, detail) in cases {
        let tree = Tree::new();
        spoil(&tree);
        let body = tree.body();
        assert_eq!(source(&body, "agents"), (state, detail));
        assert_eq!(body["agents"]["state"], state);
        assert_eq!(
            rows(&body["agents"]["rows"]).is_empty(),
            !matches!(state, "ok" | "stale")
        );
        if state == "stale" {
            assert_eq!(body["agents"]["online"], 0);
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
    assert_eq!(body["nodes"][0]["bootc_state"], "unknown");
}

#[test]
fn an_untrusted_publisher_invents_no_peers() {
    let frames = [Frame {
        uid: 7,
        doc: frame(NOW),
        dead: false,
    }];
    let seen = project_agents(&frames, 2, &HashSet::from([0]));
    assert!(seen.contributors.is_empty());
    assert_eq!(
        seen.view["sources"],
        json!([{"source": "local", "presence": "local"}])
    );
    assert_eq!(
        each(
            &seen.view["rows"],
            &["agent_id", "online", "node", "source"]
        ),
        json!([
            ["cached", null, null, "unknown"],
            ["far", null, null, "unknown"]
        ])
    );
    assert_eq!(
        (&seen.view["total"], &seen.view["online"]),
        (&json!(5), &json!(0))
    );
}

#[test]
fn missing_sources_and_settings_degrade() {
    let mut tree = Tree::new();
    tree.program("systemctl", "echo active");
    // The tool's answer is text already, where a byte order mark is an error.
    tree.program("mios-task", r#"printf '\357\273\277{"overrides":3}'"#);
    tree.put("repo/tasks.jsonl", "bad\n");
    let body = tree.body();
    assert_eq!(source(&body, "services"), ("unavailable", D_NO_SYSTEMCTL));
    assert_eq!(source(&body, "goal"), ("absent", D_NO_GOAL));
    assert_eq!(source(&body, "goals"), ("absent", D_NO_DOCS));
    assert_eq!(source(&body, "tasks"), ("corrupt", D_INVALID));
    assert_eq!(body["tasks"]["overrides"], Value::Null);

    std::fs::remove_file(tree.at("repo/tasks.jsonl")).unwrap();
    symlink("tasks.jsonl", tree.at("repo/tasks.jsonl")).unwrap();
    assert_eq!(source(&tree.body(), "tasks"), ("unavailable", D_FAILED));

    tree.toml = tree
        .toml
        .replace("refresh_s = 15\ncache_s", "refresh_s = 0\ncache_s");
    let body = tree.body();
    assert_eq!(
        (&body["refresh_s"], &body["nodes"]),
        (&json!(0), &json!([]))
    );
    assert!(SOURCES
        .iter()
        .all(|name| source(&body, name) == ("unavailable", D_CONFIG)));
    assert_eq!(poll_s(&tree.app()), 0);
}

#[test]
fn a_program_that_hangs_is_cut_off() {
    let tree = Tree::new();
    let limit = Duration::from_millis(300);
    let ask = |script: &str| {
        tree.program("slow", script);
        let from = Instant::now();
        (output(&tree.at("bin/slow"), &[], limit), from.elapsed())
    };
    for script in [
        "exec /bin/sleep 5",
        "/bin/sleep 5; echo late",
        "exec >&-; exec /bin/sleep 5",
    ] {
        let (text, took) = ask(script);
        assert_eq!(text, None, "{script}");
        assert!(
            took >= limit && took < Duration::from_secs(3),
            "{script}: {took:?}"
        );
    }
    assert_eq!(
        ask("echo out; echo no >&2; exit 4").0.as_deref(),
        Some("out\n")
    );
}

#[test]
fn answers_and_tool_runs_are_reused_until_something_changes() {
    let tree = Tree::new();
    let log = tree.at("log");
    tree.program(
        "mios-task",
        &format!("echo run >> {}; echo '[]'", log.display()),
    );
    tree.put("repo/tasks.jsonl", "{}\n");
    let runs = || read_to_string(&log).unwrap().lines().count();
    let (app, mut held) = (tree.app(), Held::default());
    aggregate(&app, &mut held, "n", NOW);
    aggregate(&app, &mut held, "n", NOW);
    assert_eq!(runs(), 2, "next and check, once");
    tree.put("repo/TASKS.md", "x");
    aggregate(&app, &mut held, "n", NOW);
    assert_eq!(runs(), 4);
    tree.put("repo/tasks.jsonl", "{}\n{}\n");
    let (body, _) = aggregate(&app, &mut held, "n", NOW);
    assert_eq!((runs(), &body["tasks"]["total"]), (6, &json!(2)));

    let first = cached_status(&app, |_| "n".into());
    assert!(Arc::ptr_eq(
        &first,
        &cached_status(&app, |_| "other".into())
    ));
}

#[test]
fn git_state_is_read_without_git() {
    let tree = Tree::new();
    let root = tree.at("repo");
    let main = |sha: Option<&str>| (sha.map(str::to_owned), Some("main".to_owned()));
    assert_eq!(git_head(&root), main(Some(SHA)));
    std::fs::remove_file(tree.at("repo/.git/refs/heads/main")).unwrap();
    assert_eq!(git_head(&root), main(None));
    tree.put(
        "repo/.git/packed-refs",
        &format!("# pack-refs\n{SHA} refs/heads/main\n"),
    );
    assert_eq!(git_head(&root), main(Some(SHA)));
    // A linked work tree.
    create_dir_all(tree.at("repo/.git/worktrees/w")).unwrap();
    create_dir_all(tree.at("w")).unwrap();
    tree.put("repo/.git/worktrees/w/HEAD", "ref: refs/heads/main\n");
    tree.put("repo/.git/worktrees/w/commondir", "../..\n");
    tree.put("w/.git", "gitdir: ../repo/.git/worktrees/w\n");
    assert_eq!(git_head(&tree.at("w")), main(Some(SHA)));
    for (head, want) in [
        (SHA, Some(SHA.to_owned())),
        ("ref: refs/heads/../../x", None),
        ("junk", None),
    ] {
        tree.put("repo/.git/HEAD", head);
        assert_eq!(git_head(&root), (want, None));
    }
}

#[test]
fn shell_patterns_match_as_in_python() {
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
    let tree = Tree::new();
    tree.put("repo/.devloop/GOALS.md", "");
    assert_eq!(
        glob(&tree.at("repo"), "./.dev*//GOALS*"),
        [".devloop/GOALS.md"]
    );
}

#[test]
fn the_script_carries_the_configured_cadence() {
    let script = "a;var RETRY_MAX_S=0;b;var RETRY_MAX_S=0;";
    assert_eq!(
        status_js(script, 15),
        "a;var RETRY_MAX_S=15;b;var RETRY_MAX_S=0;"
    );
}
