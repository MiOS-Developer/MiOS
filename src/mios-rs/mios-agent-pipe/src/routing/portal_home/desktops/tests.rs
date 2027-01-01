// AI-hint: Tests of how the Portal home page finds and lists the desktops.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/portal_home/desktops.rs
use super::super::tests::{set, table};
use super::*;
use std::os::unix::fs::PermissionsExt;

fn facts() -> Value {
    json!({
        "request": {"host": "mios-1.t.ts.net"},
        "ssot": {"peers": [{"node": "X570", "backend": "windows-interop", "address": "1.2.3.4"},
                           {"node": "away", "backend": "ssh", "address": "100.64.0.5"}],
                 "nanokvm": {"title": "AI", "port": 5000, "devices": ["kvm", "kvm-away"]}},
        "probes": {"host": {"host": "mios-1"}, "tailnet": {
            "suffix": "t.ts.net",
            "self": {"name": "mios-1", "dns_name": "mios-1.t.ts.net", "os": "linux", "tags": ["tag:blade"], "address": ""},
            "peers": [{"name": "x570", "dns_name": "x570.t.ts.net", "os": "windows", "tags": ["tag:dev"], "online": true, "address": "100.64.0.2"},
                      {"name": "kvm", "dns_name": "", "os": "linux", "tags": [], "online": true, "address": "100.64.0.77"}]}},
    })
}

/// A tree whose miosd and mios-rdp are scripts that log their arguments.
fn stubs(miosd: &str, rdp: &str) -> (tempfile::TempDir, Arc<App>, Value) {
    let tree = tempfile::tempdir().unwrap();
    let root = tree.path().to_str().unwrap();
    let tools = tree.path().join("usr/libexec/mios");
    std::fs::create_dir_all(&tools).unwrap();
    for (name, body) in [("miosd", miosd), ("mios-rdp", rdp)] {
        let script =
            format!("#!/bin/sh\n[ \"$1\" = ready ] && exit\necho \"$*\" >> {root}/calls\n{body}\n");
        let tool = tools.join(name);
        std::fs::write(&tool, script).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A program another test starts meanwhile may still hold the file open for writing.
        while let Err(why) = std::process::Command::new(&tool).arg("ready").output() {
            assert_eq!(why.kind(), std::io::ErrorKind::ExecutableFileBusy);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let app = App::for_test("", &[("MIOS_TOML_ROOT", root)]);
    let merged = json!({"terminal": {"sessions": {"program": tools.join("miosd")}}});
    (tree, app, merged)
}

#[test]
fn programs_hosts_roles_and_streams_are_checked() {
    let merged = json!({"terminal": {"sessions": {"program": "/usr/bin/miosd"}, "remote_login": {
        "worker": "miosd", "alias": "${MIOS_TERMINAL_SESSIONS_PROGRAM}", "loop": "${MIOS_TERMINAL_REMOTE_LOGIN_LOOP}"}}});
    for good in [
        "/usr/bin/miosd",
        "${MIOS_TERMINAL_SESSIONS_PROGRAM}",
        "${MIOS_TERMINAL_REMOTE_LOGIN_ALIAS}",
    ] {
        assert_eq!(program(&merged, &good.into()), "/usr/bin/miosd", "{good}");
    }
    let refused: Vec<Value> = table(json! {[
        "${MIOS_TERMINAL_NO_SUCH_PROGRAM}", "${MIOS_TERMINAL_REMOTE_LOGIN_WORKER}", "${MIOS_TERMINAL_REMOTE_LOGIN_LOOP}",
        "${MIOS_TERMINAL_SESSIONS_PROGRAM}/../sh", "${MIOS_TERMINAL_SESSIONS_PROGRAM}x", "miosd",
        "/usr/bin/miosd\n/bin/sh", "", null, 7,
    ]});
    for value in refused {
        assert_eq!(program(&merged, &value), "", "program {value}");
    }

    let shown = |facts: &Value| -> Value {
        let hosts = host_index(facts);
        hosts
            .iter()
            .map(|h| {
                json!([
                    h["name"],
                    h["backend"],
                    h["role"],
                    h["os"],
                    h["self"],
                    h["address"]
                ])
            })
            .collect()
    };
    assert_eq!(
        shown(&facts()),
        json!([
            ["mios-1", "", "node", "linux", true, ""],
            [
                "x570",
                "windows-interop",
                "node",
                "windows",
                false,
                "100.64.0.2"
            ],
            ["kvm", "", "device", "linux", false, "100.64.0.77"],
            ["away", "ssh", "node", "", false, "100.64.0.5"],
            ["kvm-away", "", "device", "", false, ""],
        ]),
        "hosts: the tailnet, the peers and the devices"
    );
    let alone = json!({"probes": {"host": {"host": "me"}, "tailnet": null}, "ssot": {"peers": []}});
    let me = json!([["me", "", "node", "linux", true, ""]]);
    assert_eq!(shown(&alone), me, "hosts: no tailnet");

    let catalogue = json!({"roles": [
        {"id": "blade", "tailscale_tag": "tag:blade", "tailscale_tags": ["tag:full"], "virtualization": ["none"]},
        {"id": "dev", "virtualization": ["wsl"]}, {"id": "node", "default": true},
        {"id": "windows", "peer_backends": ["windows-interop"], "tailscale_os": ["windows"]}]});
    let held: Vec<(Value, String, String)> = table(json! {[
        [{"tags": ["tag:blade"], "os": "linux"}, "", "blade"], [{"tags": ["tag:full"]}, "", "blade"],
        [{"os": "windows"}, "", "windows"], [{"backend": "windows-interop"}, "", "windows"],
        [{"os": "linux", "self": true}, "wsl", "dev"], [{"os": "linux"}, "wsl", "node"],
    ]});
    for (host, virt, want) in held {
        let roles = catalogue_roles(&catalogue, &host, &virt);
        assert_eq!(roles, [want], "roles {host} {virt}");
    }

    // The catalog has windows@x570 and no mios@x570.
    let bindings = HashSet::from([("windows@x570".to_owned(), "default".to_owned())]);
    let facts = facts();
    let linux = json!({"name": "b550", "dns_name": "b550.t.ts.net", "os": "linux", "online": true});
    let stream = |entry: &str, cid: &str| {
        json!({"entry": entry, "transport": "guacamole-browser", "note": "N.",
        "browser": format!("https://mios-1/guacamole/#/client/{cid}")})
    };
    let known = "d2luZG93c0B4NTcwAGMAZGVmYXVsdA%3D%3D";
    let gone = "bWlvc0B4NTcwAGMAZGVmYXVsdA%3D%3D";
    let here = "/portal/desktop?c=d2luZG93c0B4NTcwAGMAZGVmYXVsdA%3D%3D";
    let there = "https://b550.t.ts.net/#/@b550/desktops";
    let targets: Vec<(String, Value, Value, Value)> = table(json! {[
        ["a stream in the catalog", stream("windows", known), {}, [here, "N."]],
        ["a stream not in the catalog", stream("mios", gone), {}, null],
        ["a private desktop", stream("mios", gone), linux, [there, "N."]],
        ["another transport keeps its address", {"transport": "vnc", "browser": "https://x/", "help": "H."}, {}, ["https://x/", "H."]],
    ]});
    for (label, target, host, want) in targets {
        let row = target_row(&target, &facts, &host, &bindings);
        let got = row.map_or(Value::Null, |row| json!([row["browser"], row["note"]]));
        assert_eq!(got, want, "{label}");
    }
}

#[tokio::test]
async fn each_host_gets_its_own_targets() {
    // A KVM device has its own pages, and no program is run for them.
    let (tree, app, merged) = stubs("", "");
    let calls = tree.path().join("calls");
    let mut kvm = facts();
    let own = |host: &str, note| {
        json!([
            ["AI", format!("https://{host}:5000/"), note],
            ["NanoKVM viewer", format!("https://{host}/"), note]
        ])
    };
    let served = |ai, note| {
        let viewer = "https://kvm.t.ts.net:8443/";
        json!([
            ["AI", format!("https://kvm.t.ts.net:{ai}/"), note],
            ["NanoKVM viewer", viewer, note]
        ])
    };
    // Each step keeps the changes before it.
    let steps: Vec<(String, String, Value, String, Value)> = table(json! {[
        ["by address", "/ssot/nanokvm/embedded", false, "KVM", own("100.64.0.77", 129)],
        ["off the tailnet, by name", "/ssot/nanokvm/embedded", false, "kvm-away", own("kvm-away", 134)],
        ["not served, so not by its tailnet name", "/probes/tailnet/peers/1/dns_name", "kvm.t.ts.net.", "kvm", own("100.64.0.77", 129)],
        ["served", "/ssot/nanokvm/viewer_port", 8443, "kvm", served(5000, 0)],
        ["served, but this one has no tailnet name", "/ssot/nanokvm/viewer_port", 8443, "kvm-away", own("kvm-away", 134)],
        ["served and embedded", "/ssot/nanokvm/embedded", true, "kvm", served(8443, 38)],
    ]});
    for (label, path, value, host, want) in steps {
        set(&mut kvm, &path, value);
        let got = desktop_facts(&app, &kvm, &host, &merged, 5.0)
            .await
            .unwrap();
        let mut seen = Vec::new();
        for t in rows(&got["targets"]) {
            let note = str_of(&t["note"]);
            seen.push(json!([t["label"], t["web"], note.len()]));
            assert_eq!(
                note.contains("self-signed certificate"),
                note.len() > 100,
                "{label}: {note}"
            );
            assert_eq!([&t["browser"], &t["app"]], [&Value::Null; 2], "{label}");
        }
        assert_eq!(json!(seen), want, "{label}");
        assert_eq!(
            [&got["state"], &got["windows"]],
            [&json!("ok"), &Value::Null],
            "{label}"
        );
        let listed =
            json!([{"id": "ai-mode", "label": "AI"}, {"id": "viewer", "label": "NanoKVM viewer"}]);
        assert_eq!(got["catalogue"]["transports"], listed, "{label}");
    }
    assert!(!calls.exists(), "a KVM device is no MiOS node");
    kvm["ssot"]["nanokvm"]["devices"] = json!([]);
    let got = desktop_facts(&app, &kvm, "kvm", &merged, 5.0)
        .await
        .unwrap();
    assert_eq!(
        [&got["state"], &got["targets"]],
        [&json!("unavailable"), &json!([])],
        "an unlisted KVM"
    );
    let asked = std::fs::read_to_string(calls).unwrap();
    assert!(
        asked.starts_with("remote-session catalogue"),
        "an unlisted KVM is an ordinary host: {asked}"
    );

    let miosd = r#"case "$2 $*" in
        catalogue*) echo '{"roles": [{"id": "windows", "tailscale_os": ["windows"]}, {"id": "dev", "tailscale_tag": "tag:dev"},
                                     {"id": "node", "default": true}],
            "transports": [{"id": "rdp", "label": "RDP"}, {"id": "off", "enabled": false}],
            "entries": [{"id": "windows", "label": "W", "type": "graphical", "transports": ["rdp", "sunshine", "steam", "guacamole-browser"]},
                        {"id": "ide", "type": "ide", "transports": ["code-server"]},
                        {"id": "tmux", "type": "terminal", "transports": ["terminal"]}]}';;
        *"--host x570 "*"--entry windows --transport rdp") echo '{"entry": "windows", "transport": "rdp", "app": "rdp://x", "note": "N.", "help": "H.", "token": "hush"}';;
        *"--transport guacamole-browser") echo '{"entry": "windows", "transport": "guacamole-browser", "browser": "https://h/guacamole/#/client/d2luZG93c0B4NTcwAGMAZGVmYXVsdA%3D%3D"}';;
        *"--host mios-1 "*"--entry ide "*) echo '{"entry": "ide", "tunnel": "ssh -L 1:h:1 u@h", "local": "http://localhost:1/", "client_label": "Shell", "client": "code x", "password": "hush"}';;
        *"--transport sunshine") echo 'not json';;
        *) exit 1;; esac"#;
    let rdp = r#"case "$*" in
        *--rdp-file*) echo "full address:s:x570";;
        *) echo '{"host": "x570", "console_user": "", "probed": true, "options": [{"id": "a", "transport": "rdp", "default": true, "password": "hush"}, 7]}';; esac"#;
    let (tree, app, merged) = stubs(miosd, rdp);
    let got = desktop_facts(&app, &facts(), "X570", &merged, 5.0)
        .await
        .unwrap();
    assert!(!got.to_string().contains("hush"), "{got}");
    assert_eq!(
        [&got["object"], &got["host"], &got["state"]],
        ["mios.portal.home.desktops", "x570", "ok"]
    );
    assert_eq!(
        got["catalogue"]["transports"],
        json!([{"id": "rdp", "label": "RDP"}])
    );
    let targets = rows(&got["targets"]);
    // Without a Guacamole catalog no browser stream is offered.
    assert_eq!(targets.len(), 1, "{got}");
    let [app_link, note, warning] = ["app", "note", "warning"].map(|key| &targets[0][key]);
    assert_eq!(
        [app_link, note, warning],
        [&json!("rdp://x"), &json!("N. H."), &Value::Null],
        "a target's note and help"
    );
    assert_eq!(
        got["windows"],
        json!({"host": "x570", "console_user": null, "probed": true, "options": [
            {"id": "a", "transport": "rdp", "default": true, "reconnects": false, "explicit": false, "disconnects": null,
             "rdp_file": "full address:s:x570\n"}]}),
        "the Windows sessions"
    );
    let calls = std::fs::read_to_string(tree.path().join("calls")).unwrap();
    let base = format!(
        "remote-session resolve --root {} --host x570 --host-name x570 --dns-name x570.t.ts.net \
         --address 100.64.0.2 --gateway-name mios-1 --gateway-dns-name mios-1.t.ts.net --gateway-role node --role windows",
        tree.path().display()
    );
    // A browser stream is only one of the roles that Windows itself serves.
    for end in [
        "--role dev --entry windows --transport rdp",
        "--entry windows --transport guacamole-browser",
    ] {
        let resolve = format!("{base} {end}");
        assert!(
            calls.lines().any(|call| call == resolve),
            "{resolve}\n{calls}"
        );
    }
    assert!(!calls.contains("--entry tmux"), "{calls}");

    let got = desktop_facts(&app, &facts(), "mios-1", &merged, 5.0)
        .await
        .unwrap();
    assert!(!got.to_string().contains("hush"), "{got}");
    let ide = got["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["entry"] == "ide")
        .unwrap();
    let kept = ["tunnel", "local", "client_label", "client", "browser"].map(|key| &ide[key]);
    assert_eq!(
        json!(kept),
        json!([
            "ssh -L 1:h:1 u@h",
            "http://localhost:1/",
            "Shell",
            "code x",
            null
        ]),
        "the IDE"
    );

    let console = r#"case "$*" in *--rdp-file*) exit 1;; esac
        echo '{"console_user": "user", "options": [{"id": "b", "label": "L", "transport": "rdp", "user": "u", "warning": "w", "explicit": true, "disconnects": "user"}]}'"#;
    let option = json!({"id": "b", "label": "L", "transport": "rdp", "user": "u", "warning": "w", "default": false,
                        "reconnects": false, "explicit": true, "disconnects": "user"});
    let sessions =
        json!({"host": "", "console_user": "user", "probed": false, "options": [option]});
    for (label, rdp, host, want) in [
        (
            "no catalogue here",
            "exit 1",
            "mios-1",
            Some(["unavailable".into(), Value::Null]),
        ),
        (
            "no catalogue on Windows",
            "exit 1",
            "x570",
            Some(["unavailable".into(), Value::Null]),
        ),
        (
            "only the Windows sessions",
            console,
            "x570",
            Some(["ok".into(), sessions]),
        ),
        ("a host nobody knows", "exit 1", "nope", None),
    ] {
        let (_tree, app, merged) = stubs("exit 1", rdp);
        let got = desktop_facts(&app, &facts(), host, &merged, 5.0).await;
        if let Some(got) = &got {
            assert_eq!(
                [&got["catalogue"], &got["targets"]],
                [&Value::Null, &json!([])],
                "{label}"
            );
        }
        let got = got.map(|got| [got["state"].clone(), got["windows"].clone()]);
        assert_eq!(got, want, "{label}");
    }
}
