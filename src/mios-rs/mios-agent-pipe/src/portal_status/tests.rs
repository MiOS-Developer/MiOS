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
        assert!(state != "stale" || agents["online"] == 0, "{case}");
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

    // Missing sources and settings.
    let mut tree = Tree::new();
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
    std::fs::remove_file(tree.at("repo/tasks.jsonl")).unwrap();
    symlink("tasks.jsonl", tree.at("repo/tasks.jsonl")).unwrap();
    assert_eq!(
        source(&tree.body(), "tasks"),
        ("unavailable", D_FAILED),
        "a link to itself"
    );
    let valid = "refresh_s = 15\ncache_s";
    tree.toml = tree.toml.replace(valid, "refresh_s = 0\ncache_s");
    let body = tree.body();
    assert_eq!(
        (&body["refresh_s"], &body["nodes"]),
        (&json!(0), &json!([]))
    );
    for name in SOURCES {
        assert_eq!(source(&body, name), ("unavailable", D_CONFIG), "{name}");
    }
    assert_eq!(poll_s(&tree.app()), 0);
}

#[test]
fn programs_files_and_patterns_are_read_as_in_python() {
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
