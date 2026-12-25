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
            "peers": [{"name": "x570", "dns_name": "x570.t.ts.net", "os": "windows", "tags": [], "online": true, "address": "100.64.0.2"},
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
fn only_an_absolute_plain_path_is_ever_run() {
    let merged = json!({"terminal": {"sessions": {"program": "/usr/bin/miosd"}, "remote_login": {
        "worker": "miosd", "alias": "${MIOS_TERMINAL_SESSIONS_PROGRAM}", "loop": "${MIOS_TERMINAL_REMOTE_LOGIN_LOOP}"}}});
    let read = |value: &str| program(&merged, &value.into());
    for good in [
        "/usr/bin/miosd",
        "${MIOS_TERMINAL_SESSIONS_PROGRAM}",
        "${MIOS_TERMINAL_REMOTE_LOGIN_ALIAS}",
    ] {
        assert_eq!(read(good), "/usr/bin/miosd", "{good}");
    }
    for bad in [
        "${MIOS_TERMINAL_NO_SUCH_PROGRAM}",
        "${MIOS_TERMINAL_REMOTE_LOGIN_WORKER}",
        "${MIOS_TERMINAL_REMOTE_LOGIN_LOOP}",
        "${MIOS_TERMINAL_SESSIONS_PROGRAM}/../sh",
        "${MIOS_TERMINAL_SESSIONS_PROGRAM}x",
        "miosd",
        "/usr/bin/miosd\n/bin/sh",
        "",
    ] {
        assert_eq!(read(bad), "", "{bad}");
    }
    assert_eq!(program(&merged, &7.into()), "");
}

#[test]
fn hosts_are_the_tailnet_the_peers_and_the_devices() {
    let hosts = host_index(&facts());
    let seen: Vec<_> = hosts
        .iter()
        .map(|h| ["name", "backend", "role"].map(|key| str_of(&h[key])))
        .collect();
    assert_eq!(
        seen,
        [
            ["mios-1", "", "node"],
            ["x570", "windows-interop", "node"],
            ["kvm", "", "device"],
            ["away", "ssh", "node"],
            ["kvm-away", "", "device"],
        ]
    );
    assert_eq!(
        (&hosts[0]["self"], &hosts[3]["address"]),
        (&true.into(), &"100.64.0.5".into())
    );
    let alone = host_index(
        &json!({"probes": {"host": {"host": "me"}, "tailnet": null}, "ssot": {"peers": []}}),
    );
    assert_eq!(
        (&alone[0]["name"], &alone[0]["os"]),
        (&"me".into(), &"linux".into())
    );
}

#[test]
fn roles_follow_tag_backend_os_and_virtualization_else_the_default() {
    let catalogue = json!({"roles": [
        {"id": "blade", "tailscale_tag": "tag:blade", "tailscale_tags": ["tag:full"], "virtualization": ["none"]},
        {"id": "dev", "virtualization": ["wsl"]}, {"id": "node", "default": true},
        {"id": "windows", "peer_backends": ["windows-interop"], "tailscale_os": ["windows"]}]});
    for (host, virt, want) in [
        (json!({"tags": ["tag:blade"], "os": "linux"}), "", "blade"),
        (json!({"tags": ["tag:full"]}), "", "blade"),
        (json!({"os": "windows"}), "", "windows"),
        (json!({"backend": "windows-interop"}), "", "windows"),
        (json!({"os": "linux", "self": true}), "wsl", "dev"),
        (json!({"os": "linux"}), "wsl", "node"),
    ] {
        assert_eq!(catalogue_roles(&catalogue, &host, virt), [want], "{host}");
    }
}

#[tokio::test]
async fn a_kvm_device_gets_its_own_pages_and_no_program_is_run() {
    let (tree, app, merged) = stubs("", "");
    let pages = |facts: Value, host: &'static str| {
        let (app, merged) = (app.clone(), merged.clone());
        async move {
            let got = desktop_facts(&app, &facts, host, &merged, 5.0)
                .await
                .unwrap();
            let row = |t: &Value| {
                format!(
                    "{} {} {}",
                    str_of(&t["label"]),
                    str_of(&t["web"]),
                    str_of(&t["note"]).len()
                )
            };
            rows(&got["targets"]).iter().map(row).collect::<Vec<_>>()
        }
    };
    let mut facts = facts();
    assert_eq!(
        pages(facts.clone(), "KVM").await,
        [
            "AI https://100.64.0.77:5000/ 129",
            "NanoKVM viewer https://100.64.0.77/ 129"
        ]
    );
    assert_eq!(
        pages(facts.clone(), "kvm-away").await,
        [
            "AI https://kvm-away:5000/ 134",
            "NanoKVM viewer https://kvm-away/ 134"
        ]
    );
    facts["probes"]["tailnet"]["peers"][1]["dns_name"] = "kvm.t.ts.net.".into();
    facts["ssot"]["nanokvm"]["viewer_port"] = 8443.into();
    assert_eq!(
        pages(facts.clone(), "kvm").await,
        [
            "AI https://kvm.t.ts.net:5000/ 0",
            "NanoKVM viewer https://kvm.t.ts.net:8443/ 0"
        ]
    );
    facts["ssot"]["nanokvm"]["embedded"] = true.into();
    assert_eq!(
        pages(facts, "kvm").await,
        [
            "AI https://kvm.t.ts.net:8443/ 38",
            "NanoKVM viewer https://kvm.t.ts.net:8443/ 38"
        ]
    );
    assert!(!tree.path().join("calls").exists());
}

#[tokio::test]
async fn a_windows_host_gets_the_resolved_targets_and_its_rdp_files() {
    let miosd = r#"case "$2 $*" in
        catalogue*) echo '{"roles": [{"id": "windows", "tailscale_os": ["windows"]}, {"id": "node", "default": true}],
            "transports": [{"id": "rdp", "label": "RDP"}, {"id": "off", "enabled": false}],
            "entries": [{"id": "windows", "label": "W", "type": "graphical", "transports": ["rdp", "sunshine", "steam"]},
                        {"id": "tmux", "type": "terminal", "transports": ["terminal"]}]}';;
        *"--entry windows --transport rdp") echo '{"entry": "windows", "transport": "rdp", "app": "rdp://x", "note": "N.", "help": "H.", "token": "hush"}';;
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
        (&got["host"], &got["state"]),
        (&"x570".into(), &"ok".into())
    );
    assert_eq!(
        got["catalogue"]["transports"],
        json!([{"id": "rdp", "label": "RDP"}])
    );
    let targets = rows(&got["targets"]);
    assert_eq!((targets.len(), &targets[0]["note"]), (1, &"N. H.".into()));
    assert_eq!(
        (&targets[0]["app"], &targets[0]["warning"]),
        (&"rdp://x".into(), &Value::Null)
    );
    assert_eq!(
        got["windows"],
        json!({"host": "x570", "console_user": null, "probed": true, "options": [
            {"id": "a", "transport": "rdp", "default": true, "reconnects": false, "explicit": false, "disconnects": null,
             "rdp_file": "full address:s:x570\n"}]})
    );
    let calls = std::fs::read_to_string(tree.path().join("calls")).unwrap();
    let root = tree.path().display();
    let resolve = format!(
        "remote-session resolve --root {root} --host x570 --host-name x570 --dns-name x570.t.ts.net \
         --address 100.64.0.2 --gateway-name mios-1 --gateway-dns-name mios-1.t.ts.net --gateway-role node \
         --role windows --entry windows --transport rdp"
    );
    assert!(calls.lines().any(|call| call == resolve), "{calls}");
    assert!(!calls.contains("--entry tmux"));
}

#[tokio::test]
async fn a_host_without_a_catalogue_is_unavailable() {
    let (_tree, app, merged) = stubs("exit 1", "exit 1");
    for host in ["mios-1", "x570"] {
        let got = desktop_facts(&app, &facts(), host, &merged, 5.0)
            .await
            .unwrap();
        assert_eq!(
            (&got["state"], &got["catalogue"], &got["windows"]),
            (&"unavailable".into(), &Value::Null, &Value::Null)
        );
    }
    assert!(desktop_facts(&app, &facts(), "nope", &merged, 5.0)
        .await
        .is_none());
}
