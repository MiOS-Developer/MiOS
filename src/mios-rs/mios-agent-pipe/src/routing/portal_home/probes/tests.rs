// AI-hint: Tests of how the Portal home page asks each service if it answers.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/portal_home/probes.rs
use super::super::{home_config, ssot_facts};
use super::*;
use axum::{routing::get, Router};

#[test]
fn programs_are_read_field_by_field_and_each_machine_has_its_address() {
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
    let tailnet = json!({"suffix": "tail1234.ts.net",
        "self": {"name": "mios-1", "dns_name": "mios-1.tail1234.ts.net", "os": "linux",
                 "tags": ["tag:mios-blade"], "online": true, "address": "100.64.0.1"},
        "peers": [{"name": "b550", "dns_name": "", "os": "", "tags": [], "online": false, "address": "fd7a::3"}]});
    for (raw, want) in [
        (&raw[..], Some(tailnet)),
        (b"not json", None),
        (b"[]", None),
    ] {
        let label = String::from_utf8_lossy(raw);
        assert_eq!(parse_tailnet(raw), want, "tailnet {label}");
    }

    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("c.service");
    let unit = "[Unit]\nConditionPathExists=/srv/x\nEnvironment=SECRET=1\n[Service]\n";
    std::fs::write(&file, unit).unwrap();
    for (since, file, unmet) in [
        ("9", &*file, json!(["PathExists=/srv/x"])),
        ("9", Path::new("/nonexistent"), json!(["a start condition"])),
        ("0", &*file, json!([])), // never started, so its conditions were never checked
    ] {
        let units = parse_units(&format!(
            "Id=a.service\nLoadState=loaded\nActiveState=active\nSubState=running\nUnitFileState=enabled\n\
             Description=A = b\u{2028}more\n\nId=b.service\nLoadState=not-found\nActiveState=inactive\n\n\
             Id=c.service\nConditionResult=no\nConditionTimestampMonotonic={since}\nFragmentPath={}\n",
            file.display()
        ));
        let label = format!("units {since} {}", file.display());
        assert_eq!(
            units["a.service"],
            json!({"load": "loaded", "active": "active", "sub": "running", "file": "enabled",
                                              "desc": "A = b", "result": "", "unmet": []}),
            "{label}"
        );
        let b = &units["b.service"];
        assert_eq!(
            [&b["load"], &b["active"]],
            ["not-found", "inactive"],
            "{label}"
        );
        assert_eq!(units["c.service"]["unmet"], unmet, "{label}");
    }

    let row = |mount, source, kind, network| json!({"mount": mount, "source": source, "type": kind, "size_gb": null, "used_pct": null, "network": network});
    assert_eq!(
        parse_volumes(
            "50 48 252:1 /var /var/lib rw - xfs /dev/mapper/root rw\n48 1 252:1 / / rw - xfs /dev/mapper/root rw\n\
             51 48 0:5 / /proc rw - proc proc rw\n52 48 0:99 / /mnt/a\\040b rw - ceph 100.64.0.1:/ rw,secret=x\nbroken\n",
        ),
        [row("/", "/dev/mapper/root", "xfs", false), row("/mnt/a b", "100.64.0.1:/", "ceph", true)],
        "volumes: one row for each device, without mount options"
    );
    let measured = |v: &&Value| !v["used_pct"].is_null();
    for v in volumes().iter().filter(measured) {
        assert_eq!(
            v["network"], false,
            "a network volume is never measured: {v}"
        );
    }

    let raw = json!([
        {"ifname": "lo", "link_type": "loopback"}, {"ifname": "veth1", "link_type": "ether"},
        {"ifname": "eth-none", "link_type": "ether", "operstate": "UNKNOWN", "flags": ["UP"], "address": "aa:bb:cc:dd:ee:ff",
         "addr_info": [{"local": "192.0.2.4", "scope": "global"}, {"local": "fe80::1", "scope": "link"}],
         "stats64": {"rx": {"bytes": 7}}},
        {"ifname": "eth-two", "link_type": "ether", "operstate": "UP", "stats64": {"rx": {"bytes": 7}, "tx": {"bytes": 8}}},
        {"ifname": "eth-off", "link_type": "ether", "operstate": "DOWN", "flags": ["UP"]}]);
    let shown = json!([
        {"name": "eth-none", "state": "up", "speed_mbps": null, "addresses": ["192.0.2.4"], "rx": 7, "tx": 0},
        {"name": "eth-two", "state": "up", "speed_mbps": null, "addresses": [], "rx": 7, "tx": 8},
        {"name": "eth-off", "state": "down", "speed_mbps": null, "addresses": [], "rx": 0, "tx": 0}]);
    let raw = format!("\u{feff}{raw}");
    assert_eq!(json!(parse_interfaces(raw.as_bytes())), shown, "interfaces");
    let none = parse_interfaces(b"");
    assert_eq!(none, None, "interfaces: no answer is not an empty list");

    let info = json!({"container": "mios-forge", "state": "running", "image": "forgejo", "Env": "TOKEN=x"});
    let podman = json!({"port": {"8400": info, "222": info}, "name": {"mios-forge": info}});
    let shown =
        json!({"name": "mios-forge", "state": "running", "image": "forgejo", "ports": [222, 8400]});
    assert_eq!(containers(&podman), [shown], "containers");

    let users = [
        "root:hash:0:0:Super User:/root:/bin/bash",
        "mios:hash:1001:1001::/x:/bin/bash",
        "user:hash:1000:1000:A Person,,,:/x:/bin/bash",
        "bin:hash:1:1::/:/bin/bash",
        "svc:hash:1002:1::/:/usr/sbin/nologin",
        "nobody:hash:65534:1::/:/bin/sh",
        "broken",
    ];
    let users = users.map(|line| line.split(':').map(str::to_owned).collect());
    assert_eq!(
        json!(accounts(&users, &["user"])),
        json!([
            {"name": "mios", "full": "", "uid": 1001, "admin": false, "role": "MiOS system account"},
            {"name": "user", "full": "A Person", "uid": 1000, "admin": true, "role": "person"},
            {"name": "root", "full": "Super User", "uid": 0, "admin": true, "role": "system administrator"},
        ]),
        "accounts"
    );

    let raw = json!({
        "nodes": [{"name": "mios-1", "local": true, "online": true, "error": null,
                   "sessions": [{"name": "tmux-os", "windows": 3, "attached": true, "socket": "/tmp/s"}]},
                  {"name": "voter", "error": "no MiOS session service"}, {"name": "other", "error": "gone"}, {"name": "a b"}],
        "global": {"systems": [{"selector": "seat0", "ready": true, "uid": 7}]}, "uid": 1000,
    });
    let raw = raw.to_string().into_bytes();
    let notes = str_map(&json!({"voter": "Votes only."}));
    let got = parse_sessions(&raw, Some(12), 120, &notes);
    assert!(!got.to_string().contains("uid"), "{got}");
    let nodes = rows(&got["nodes"]).iter();
    let nodes: Value = nodes
        .map(|n| json!([n["sessions"], n["note"], n["error"]]))
        .collect();
    assert_eq!(
        nodes,
        json!([[[{"name": "tmux-os", "windows": 3, "attached": true}], "", null], [[], "Votes only.", null], [[], "", "gone"]]),
        "sessions"
    );
    for (raw, age, limit, state, detail) in [
        (&raw[..], Some(12), 120, "ok", "snapshot fresh"),
        (&raw, Some(500), 120, "stale", "snapshot stale"),
        (&raw, Some(500), 0, "ok", "snapshot fresh"),
        (b"{", None, 120, "corrupt", "snapshot unreadable"),
        (b"{}", None, 120, "corrupt", "snapshot schema mismatch"),
    ] {
        let got = parse_sessions(raw, age, limit, &notes);
        let label = format!("sessions {age:?} of {limit}, {detail}");
        assert_eq!([&got["state"], &got["detail"]], [state, detail], "{label}");
    }

    // ---- other machines and services are asked at their own address
    let mut ssot = json!({
        "ports": {"agent_pipe": 8700, "cockpit": 8300, "forge": 8400, "hid": 1}, "node_os": ["Linux"], "host_tags": ["tag:x"],
        "home": {"hide_apps": ["hid"], "app_paths": {"forge": "/f/"}}, "nanokvm": {"devices": ["KVM"]},
        "serve": {"enabled": true, "routes": {
            "portal": {"enabled": true, "proto": "https", "front_door": true, "upstream": "agent_pipe"},
            "raw": {"proto": "tcp", "upstream": "cockpit"}, "h": {"proto": "https", "upstream": "hid"}}},
        "services": {"enabled": false, "items": {"app": {"enabled": false, "routes": ["raw", "portal"]},
                                                 "tcp": {"enabled": true, "routes": ["raw", "gone"]}}},
    });
    let peer = |name: &str, os: &str, online: bool, dns: &str| {
        json!({"name": name, "dns_name": dns, "os": os,
        "online": online, "tags": [], "address": "100.64.0.9"})
    };
    let tailnet = json!({"suffix": "t.ts.net.", "peers": [
        peer("b550", "linux", true, "b550.t.ts.net"), peer("bare", "linux", true, ""),
        peer("off", "linux", false, "off.t.ts.net"), peer("x570", "windows", true, "x570.t.ts.net"),
        peer("phone", "iOS", true, "phone.t.ts.net"), peer("kvm", "linux", true, "kvm.t.ts.net")]});
    let address = json!("http://100.64.0.9:8700/login");
    for (served, tailnet, portals, services) in [
        (
            true,
            &tailnet,
            json!({"b550.t.ts.net": "https://b550.t.ts.net/login", "100.64.0.9": address}),
            json!({"app": "https://app.t.ts.net/"}),
        ),
        (
            false,
            &tailnet,
            json!({"b550.t.ts.net": "http://b550.t.ts.net:8700/login", "100.64.0.9": address}),
            json!({"app": "https://app.t.ts.net/"}),
        ),
        (true, &Value::Null, json!({}), json!({})),
    ] {
        ssot["serve"]["enabled"] = served.into();
        let label = format!("served {served}, tailnet {}", !tailnet.is_null());
        assert_eq!(
            json!(portal_probe_targets(&ssot, tailnet)),
            portals,
            "portals, {label}"
        );
        assert_eq!(
            json!(service_probe_targets(&ssot, tailnet)),
            services,
            "services, {label}"
        );
    }
    let (app, settings) = super::super::tests::shipped();
    let own = ssot_facts(&app, &settings, &home_config(&app, &settings).unwrap());
    assert_eq!(
        json!(portal_probe_targets(&own, &tailnet))["b550.t.ts.net"],
        "https://b550.t.ts.net/login",
        "portals, shipped settings"
    );
    let urls = str_map(&json!({
        "a": "https://localhost:${MIOS_PORTS_COCKPIT}", "b": "http://127.0.0.1:${MIOS_PORTS_FORGE}/x",
        "c": "http://localhost:${MIOS_PORTS_HID}/", "d": "https://example.org:${MIOS_PORTS_COCKPIT}/"}));
    assert_eq!(
        json!(app_probe_targets(&ssot, &urls)),
        json!([
            ["agent_pipe", "http", 8700, "/"],
            ["cockpit", "https", 8300, "/"],
            ["forge", "http", 8400, "/f/"]
        ]),
        "apps"
    );
}

/// Real programs, listeners and files of this machine, whatever is installed here.
#[tokio::test]
async fn this_machine_is_asked_within_a_time_limit() {
    let long = format!("head -c {} /dev/zero", MAX_OUT + 1);
    for (argv, limit, want) in [
        (&["sh", "-c", "echo a; exit 3"][..], 5.0, (3, &b"a\n"[..])),
        (&["/nonexistent"], 5.0, (-1, b"")),
        (&["sh", "-c", "echo a; exec sleep 30"], 0.2, (-1, b"")),
        (&["sh", "-c", &long], 5.0, (0, b"")),
    ] {
        let (code, said) = run(argv, limit).await;
        assert_eq!((code, &said[..]), want, "{argv:?}");
    }

    let models = || async { r#"{"data": [{"id": "small"}, {"id": ""}, 7]}"# };
    let served = Router::new().route("/v1/models", get(models)).route(
        "/down",
        get(|| async { axum::http::StatusCode::BAD_GATEWAY }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, served).await });
    let up = json!({"ok": true, "ms": null, "status": 200, "models": ["small"]});
    let down = json!({"ok": false, "ms": null, "status": 502});
    for (scheme, path, plain, want) in [
        ("http", "/v1/models", true, &up),
        ("https", "/v1/models", true, &up), // a plain listener answers for https
        (
            "https",
            "/v1/models",
            false,
            &json!({"ok": false, "ms": null}),
        ),
        ("http", "/down", true, &down),
    ] {
        let url = format!("{scheme}://127.0.0.1:{port}{path}");
        let mut got = http_probe(url, true, plain, 5.0, true).await;
        assert!(got["ms"].take().is_u64(), "{scheme} {path} {got}");
        assert_eq!(&got, want, "{scheme} {path}, plain {plain}");
    }
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", silent.local_addr().unwrap());
    let got = http_probe(url, false, true, 0.5, true).await;
    assert_eq!(got["ok"], false, "a silent listener");
    let ms = got["ms"].as_u64().unwrap();
    assert!(
        (450..900).contains(&ms),
        "a silent listener costs one time limit: {got}"
    );

    let app = App::for_test("[network]\nloopback = \"127.0.0.1\"", &[]);
    let ssot = json!({"ports": {"lane": 1, "both": port}, "home": {"lanes": ["lane", "gone", "both"]},
        "serve": {"routes": {"b": {"proto": "https", "upstream": "both"}}}});
    let got = collect(&app, &crate::kernel::config::merged(&app), &ssot, 5.0).await;
    let keys: Vec<_> = entries(&got).map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys.join(" "),
        "host tailnet portals services units failed_units volumes network containers accounts lanes apps sessions"
    );
    assert!(got["host"]["kernel"].is_string(), "{got}");
    assert_eq!(got["lanes"]["lane"]["ok"], false, "a lane nobody serves");
    assert_eq!(
        got["lanes"]["both"]["status"], 404,
        "a lane that is a page too"
    );
    assert_eq!(
        got["lanes"]["both"], got["apps"]["both"],
        "a lane that is a page too"
    );
    assert_eq!(got["sessions"]["state"], "unavailable");

    // A session snapshot must belong to the operator alone.
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: getuid has no arguments and cannot fail.
    let uid = unsafe { libc::getuid() }.to_string();
    let users = records("passwd", None, 5.0).await;
    let me = users.into_iter().find(|user| user[2] == uid).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let pinned = Arc::new(json!({
        "portal": {"status": {"snapshot_dir": folder.path(), "stale_after_s": 120}}, "identity": {"username": me[0]}}));
    let file = folder.path().join(format!("sessions-{uid}.json"));
    for (label, mode, merged, want) in [
        ("no file", None, &pinned, "absent"),
        ("only the owner writes", Some(0o644), &pinned, "ok"),
        ("the group writes too", Some(0o664), &pinned, "refused"),
        ("no operator", None, &Arc::new(json!({})), "unavailable"),
    ] {
        if let Some(mode) = mode {
            std::fs::write(&file, r#"{"nodes": []}"#).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let got = read_sessions(merged.clone(), 5.0).await;
        assert_eq!(got["state"], want, "snapshot: {label}");
    }
}
