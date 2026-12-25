use super::*;
use axum::{routing::get, Router};

#[test]
fn the_tailnet_keeps_only_plain_names() {
    let raw = json!({
        "MagicDNSSuffix": "tail1234.ts.net",
        "Self": {"HostName": "mios-1", "DNSName": "mios-1.tail1234.ts.net.", "OS": "linux", "Online": true,
                 "Tags": ["tag:mios-blade"], "TailscaleIPs": ["fd7a::1", "100.64.0.1"]},
        "Peer": {"k1": {"HostName": "b550", "Tags": null, "Online": false, "TailscaleIPs": ["fd7a::3"]},
                 "k2": {"HostName": "bad name;rm", "OS": "linux"}},
    });
    // One name that is no UTF-8 costs that node, not the list.
    let raw = raw.to_string().replace("bad name", "bad\u{1}").into_bytes();
    let raw = Vec::from_iter(raw.into_iter().map(|b| if b == 1 { 0xe9 } else { b }));
    let tailnet = parse_tailnet(&raw).unwrap();
    assert_eq!(
        tailnet,
        json!({"suffix": "tail1234.ts.net",
               "self": {"name": "mios-1", "dns_name": "mios-1.tail1234.ts.net", "os": "linux",
                        "tags": ["tag:mios-blade"], "online": true, "address": "100.64.0.1"},
               "peers": [{"name": "b550", "dns_name": "", "os": "", "tags": [], "online": false, "address": "fd7a::3"}]})
    );
    assert_eq!(parse_tailnet(b"not json"), None);
    assert_eq!(parse_tailnet(b"[]"), None);
}

#[test]
fn a_skipped_unit_says_which_condition_failed() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("c.service");
    std::fs::write(
        &file,
        "[Unit]\nConditionPathExists=/srv/x\nEnvironment=SECRET=1\n",
    )
    .unwrap();
    let show = |since: &str, file: &Path| {
        let raw = format!(
            "Id=a.service\nLoadState=loaded\nDescription=A = b\u{2028}more\n\nId=c.service\nConditionResult=no\n\
             ConditionTimestampMonotonic={since}\nFragmentPath={}\n",
            file.display()
        );
        parse_units(&raw)
    };
    let units = show("9", &file);
    assert_eq!(units["a.service"]["desc"], "A = b");
    assert_eq!(units["a.service"]["unmet"], json!([]));
    assert_eq!(units["c.service"]["unmet"], json!(["PathExists=/srv/x"]));
    assert_eq!(
        show("9", Path::new("/nonexistent"))["c.service"]["unmet"],
        json!(["a start condition"])
    );
    assert_eq!(show("0", &file)["c.service"]["unmet"], json!([]));
}

#[test]
fn volumes_are_one_row_per_device_without_mount_options() {
    let rows = parse_volumes(
        "50 48 252:1 /var /var/lib rw - xfs /dev/mapper/root rw\n48 1 252:1 / / rw - xfs /dev/mapper/root rw\n\
         51 48 0:5 / /proc rw - proc proc rw\n52 48 0:99 / /mnt/a\\040b rw - ceph 100.64.0.1:/ rw,secret=x\nbroken\n",
    );
    let row = |mount, source, kind, network| json!({"mount": mount, "source": source, "type": kind, "size_gb": null, "used_pct": null, "network": network});
    assert_eq!(
        rows,
        [
            row("/", "/dev/mapper/root", "xfs", false),
            row("/mnt/a b", "100.64.0.1:/", "ceph", true)
        ]
    );
}

#[test]
fn interfaces_containers_and_accounts_are_whitelisted() {
    let raw = json!([
        {"ifname": "lo", "link_type": "loopback"}, {"ifname": "veth1", "link_type": "ether"},
        {"ifname": "eth-none", "link_type": "ether", "operstate": "UNKNOWN", "flags": ["UP"], "address": "aa:bb:cc:dd:ee:ff",
         "addr_info": [{"local": "192.0.2.4", "scope": "global"}, {"local": "fe80::1", "scope": "link"}],
         "stats64": {"rx": {"bytes": 7}}}]);
    assert_eq!(
        parse_interfaces(format!("\u{feff}{raw}").as_bytes()).unwrap(),
        [
            json!({"name": "eth-none", "state": "up", "speed_mbps": null, "addresses": ["192.0.2.4"], "rx": 7, "tx": 0})
        ]
    );
    assert_eq!(parse_interfaces(b""), None);

    let info = json!({"container": "mios-forge", "state": "running", "image": "forgejo", "Env": "TOKEN=x"});
    let podman = json!({"port": {"8400": info, "222": info}, "name": {"mios-forge": info}});
    assert_eq!(
        containers(&podman),
        [
            json!({"name": "mios-forge", "state": "running", "image": "forgejo", "ports": [222, 8400]})
        ]
    );

    let users: Vec<Vec<String>> = [
        "root:hash:0:0:Super User:/root:/bin/bash",
        "mios:hash:1001:1001::/x:/bin/bash",
        "user:hash:1000:1000:A Person,,,:/x:/bin/bash",
        "bin:hash:1:1::/:/bin/bash",
        "svc:hash:1002:1::/:/usr/sbin/nologin",
        "nobody:hash:65534:1::/:/bin/sh",
        "broken",
    ]
    .iter()
    .map(|line| line.split(':').map(str::to_owned).collect())
    .collect();
    assert_eq!(
        accounts(&users, &["user"]),
        [
            json!({"name": "mios", "full": "", "uid": 1001, "admin": false, "role": "MiOS system account"}),
            json!({"name": "user", "full": "A Person", "uid": 1000, "admin": true, "role": "person"}),
            json!({"name": "root", "full": "Super User", "uid": 0, "admin": true, "role": "system administrator"}),
        ]
    );
}

#[test]
fn a_session_snapshot_is_read_field_by_field() {
    let raw = json!({
        "nodes": [{"name": "mios-1", "local": true, "online": true, "error": null,
                   "sessions": [{"name": "tmux-os", "windows": 3, "attached": true, "socket": "/tmp/s"}]},
                  {"name": "voter", "error": "no MiOS session service"}, {"name": "other", "error": "gone"}, {"name": "a b"}],
        "global": {"systems": [{"selector": "seat0", "ready": true, "uid": 7}]}, "uid": 1000,
    });
    let raw = raw.to_string().into_bytes();
    let notes = str_map(&json!({"voter": "Votes only."}));
    let got = parse_sessions(&raw, Some(12), 120, &notes);
    assert_eq!(
        (&got["state"], rows(&got["nodes"]).len()),
        (&"ok".into(), 3)
    );
    let sessions = json!([{"name": "tmux-os", "windows": 3, "attached": true}]);
    assert_eq!(got["nodes"][0]["sessions"], sessions);
    assert_eq!(
        (&got["nodes"][1]["note"], &got["nodes"][1]["error"]),
        (&"Votes only.".into(), &Value::Null)
    );
    assert_eq!(
        (&got["nodes"][2]["note"], &got["nodes"][2]["error"]),
        (&"".into(), &"gone".into())
    );
    assert!(!got.to_string().contains("uid"));
    assert_eq!(
        parse_sessions(&raw, Some(500), 120, &notes)["state"],
        "stale"
    );
    assert_eq!(parse_sessions(&raw, Some(500), 0, &notes)["state"], "ok");
    assert_eq!(
        parse_sessions(b"{", None, 120, &notes)["detail"],
        "snapshot unreadable"
    );
    assert_eq!(
        parse_sessions(b"{}", None, 120, &notes)["detail"],
        "snapshot schema mismatch"
    );
}

#[test]
fn other_machines_and_services_are_asked_at_their_own_address() {
    let mut ssot = json!({
        "ports": {"agent_pipe": 8700, "cockpit": 8300, "forge": 8400, "hid": 1}, "node_os": ["Linux"], "host_tags": ["tag:x"],
        "home": {"hide_apps": ["hid"], "app_paths": {"forge": "/f/"}}, "nanokvm": {"devices": ["KVM"]},
        "serve": {"enabled": true, "routes": {
            "portal": {"enabled": true, "proto": "https", "front_door": true, "upstream": "agent_pipe"},
            "raw": {"proto": "tcp", "upstream": "cockpit"}, "h": {"proto": "https", "upstream": "hid"}}},
        "services": {"items": {"app": {"routes": ["raw", "portal"]}, "tcp": {"routes": ["raw", "gone"]}}},
    });
    let peer = |name: &str, os: &str, online: bool, dns: bool| {
        let dns = if dns {
            format!("{name}.t.ts.net")
        } else {
            String::new()
        };
        json!({"name": name, "dns_name": dns, "os": os, "online": online, "tags": [], "address": "100.64.0.9"})
    };
    let tailnet = json!({"suffix": "t.ts.net.", "peers": [
        peer("b550", "linux", true, true), peer("bare", "linux", true, false), peer("off", "linux", false, true),
        peer("phone", "iOS", true, true), peer("kvm", "linux", true, true)]});
    assert_eq!(
        json!(portal_probe_targets(&ssot, &tailnet)),
        json!({"b550.t.ts.net": "https://b550.t.ts.net/login", "100.64.0.9": "http://100.64.0.9:8700/login"})
    );
    ssot["serve"]["enabled"] = false.into();
    let plain = portal_probe_targets(&ssot, &tailnet);
    assert_eq!(plain["b550.t.ts.net"], "http://b550.t.ts.net:8700/login");
    assert!(portal_probe_targets(&ssot, &Value::Null).is_empty());
    assert_eq!(
        json!(service_probe_targets(&ssot, &tailnet)),
        json!({"app": "https://app.t.ts.net/"})
    );
    assert!(service_probe_targets(&ssot, &Value::Null).is_empty());

    let urls = str_map(&json!({
        "a": "https://localhost:${MIOS_PORTS_COCKPIT}", "b": "http://127.0.0.1:${MIOS_PORTS_FORGE}/x",
        "c": "http://localhost:${MIOS_PORTS_HID}/", "d": "https://example.org:${MIOS_PORTS_COCKPIT}/"}));
    let row =
        |key: &str, scheme: &str, port, path: &str| (key.into(), scheme.into(), port, path.into());
    assert_eq!(
        app_probe_targets(&ssot, &urls),
        [
            row("agent_pipe", "http", 8700, "/"),
            row("cockpit", "https", 8300, "/"),
            row("forge", "http", 8400, "/f/")
        ]
    );
}

#[tokio::test]
async fn programs_that_fail_hang_or_say_too_much_give_nothing() {
    assert_eq!(
        run(&["sh", "-c", "echo a; exit 3"], 5.0).await,
        (3, b"a\n".to_vec())
    );
    assert_eq!(run(&["/nonexistent"], 5.0).await, (-1, Vec::new()));
    assert_eq!(
        run(&["sh", "-c", "echo a; exec sleep 30"], 0.2).await,
        (-1, Vec::new())
    );
    let long = format!("head -c {} /dev/zero", MAX_OUT + 1);
    assert_eq!(run(&["sh", "-c", &long], 5.0).await, (0, Vec::new()));
}

#[tokio::test]
async fn lanes_and_pages_are_probed_and_a_plain_listener_answers_for_https() {
    let served = Router::new()
        .route(
            "/v1/models",
            get(|| async { r#"{"data": [{"id": "small"}, {"id": ""}, 7]}"# }),
        )
        .route(
            "/down",
            get(|| async { axum::http::StatusCode::BAD_GATEWAY }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, served).await });
    let probe = |scheme: &str, path: &str, models, plain| {
        let url = format!("{scheme}://127.0.0.1:{port}{path}");
        async move {
            let mut got = http_probe(url, models, plain, 5.0, true).await;
            assert!(got["ms"].take().is_u64());
            got
        }
    };
    let up = json!({"ok": true, "ms": null, "status": 200, "models": ["small"]});
    assert_eq!(probe("http", "/v1/models", true, true).await, up);
    assert_eq!(probe("https", "/v1/models", true, true).await, up);
    assert_eq!(
        probe("https", "/v1/models", true, false).await,
        json!({"ok": false, "ms": null})
    );
    assert_eq!(
        probe("http", "/down", true, true).await,
        json!({"ok": false, "ms": null, "status": 502})
    );
}

#[tokio::test]
async fn a_silent_listener_costs_one_time_limit() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    let got = http_probe(url, false, true, 0.5, true).await;
    assert_eq!(got["ok"], false);
    assert!((450..900).contains(&got["ms"].as_u64().unwrap()), "{got}");
}

/// The whole round on this machine: whatever is installed here, every part of the answer is there.
#[tokio::test]
async fn a_machine_without_the_mesh_still_gives_every_part() {
    let served = Router::new().route("/v1/models", get(|| async { "{}" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, served).await });
    let app = App::for_test("[network]\nloopback = \"127.0.0.1\"", &[]);
    let ssot = json!({"ports": {"lane": 1, "both": port}, "home": {"lanes": ["lane", "gone", "both"]},
        "serve": {"routes": {"b": {"proto": "https", "upstream": "both"}}}});
    let got = collect(&app, &crate::kernel::config::merged(&app), &ssot, 5.0).await;
    let keys: Vec<_> = got
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "host",
            "tailnet",
            "portals",
            "services",
            "units",
            "failed_units",
            "volumes",
            "network",
            "containers",
            "accounts",
            "lanes",
            "apps",
            "sessions"
        ]
    );
    assert!(got["host"]["kernel"].is_string());
    assert_eq!(got["lanes"]["lane"]["ok"], false);
    assert_eq!(got["lanes"]["both"]["status"], 404);
    assert_eq!(got["lanes"]["both"], got["apps"]["both"]);
    assert_eq!(got["sessions"]["state"], "unavailable");
}

#[tokio::test]
async fn a_snapshot_must_belong_to_the_operator_alone() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: getuid has no arguments and cannot fail.
    let uid = unsafe { libc::getuid() }.to_string();
    let me = records("passwd", None, 5.0)
        .await
        .into_iter()
        .find(|user| user[2] == uid)
        .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let pinned = Arc::new(json!({
        "portal": {"status": {"snapshot_dir": folder.path(), "stale_after_s": 120}}, "identity": {"username": me[0]}}));
    assert_eq!(read_sessions(pinned.clone(), 5.0).await["state"], "absent");
    let file = folder.path().join(format!("sessions-{uid}.json"));
    std::fs::write(&file, r#"{"nodes": []}"#).unwrap();
    let mode =
        |bits| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(bits)).unwrap();
    mode(0o644);
    assert_eq!(read_sessions(pinned.clone(), 5.0).await["state"], "ok");
    mode(0o664);
    assert_eq!(read_sessions(pinned, 5.0).await["state"], "refused");
    assert_eq!(
        read_sessions(json!({}).into(), 5.0).await["state"],
        "unavailable"
    );
}
