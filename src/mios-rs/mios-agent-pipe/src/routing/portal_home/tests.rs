use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

const HOME: &str = r#"
    [portal]
    public_host = "portal.example.org"
    [portal.home]
    enabled = true
    title = "MiOS"
    refresh_s = 15
    cache_s = 10
    desktops_cache_s = 60
    probe_timeout_s = 3
    phone_max_px = 760
    hosts_show_offline = true
    mesh_limits = [600, 120]
    nav = [{ id = "logs", label = "Logs", cockpit = "/system/logs" }, { id = "b", label = "B", cockpit = "//evil.test/x" }, { id = "B" }]
    lanes = ["llm_light"]
    hide_apps = ["portal"]
    app_paths = { cockpit = "/x/", bad = "x" }
    [ports]
    agent_pipe = 8700
    cockpit = 8300
    wrong = "1"
    categories = { webui = { members = ["cockpit"], doc = "Pages" } }
    [tailscale.serve]
    enabled = true
    defaults = { proto = "https", path = "/" }
    routes.portal = { enabled = true, front_door = true, upstream = "agent_pipe", require_auth = true, auth_probe_paths = ["/hush"] }
    [units]
    code_server = "code.service"
    cockpit = "cockpit.service"
    [quadlets.scope]
    user = ["code"]
    [nanokvm]
    enabled = true
    ssh_user = "hush"
    devices = ["kvm-1.", "bad name"]
    ai_mode = { title = "AI Mode", port = 5000, embedded = true }
    viewer = { port = 70000 }
    hdmi = { capture_modes = ["1920x1080@60", 4], preferred = "1920x1080@60", passthrough_vrr = true }
    [k3s]
    workloads = { "open-webui" = { tailscale_service = "open-webui", port_key = "open_webui", class = "K-and-more", image = "hush" }, Bad = {}, off = 1 }
    per_blade = { cockpit = "this machine's own", odd = 3, "No id" = "x" }
    [[terminal.sessions.peers]]
    node = "x570"
    backend = "windows-interop"
    identity_file = "/hush"
    [identity]
    default_password = "hush"
"#;

/// A tree with the Portal's files, and the App that serves it.
fn install(settings: &str) -> (tempfile::TempDir, Arc<App>) {
    let tree = tempfile::tempdir().unwrap();
    for (file, body) in [
        ("portal/home.js", "run()"),
        ("branding/living-wallpaper.html", "<p>w"),
    ] {
        let path = tree.path().join("usr/share/mios").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let root = tree.path().to_str().unwrap();
    let app = App::for_test(settings, &[("MIOS_TOML_ROOT", root)]);
    app.preset(portal::PortalServices(vec![
        json!({"name": "A<b", "port": 8300, "path": "/"}),
    ]));
    let probes = json!({
        "host": {"host": "mios-1", "cpu": 16, "cpu_ticks": [5, 10], "secret": 1},
        "tailnet": {"suffix": "tail1234.ts.net.", "self": null, "peers": []},
        "volumes": [{"mount": "/srv", "used_pct": 10}, {"mount": "/", "used_pct": 93}],
        "containers": [{"name": "secret-name", "state": "running"}, {"name": "b", "state": "exited"}],
        "failed_units": ["mios-searxng.service"],
        "sessions": {"systems": [{"selector": "a", "ready": true}, {"selector": "b", "ready": false}]},
    });
    *held(&app.part::<Cache>().facts) = Some(Probed {
        at: py::now(),
        ssot: json!({"public_host": "portal.example.org"}).into(),
        probes: probes.into(),
    });
    (tree, app)
}

async fn ask(
    app: &Arc<App>,
    method: &str,
    path: &str,
    signed_in: bool,
    headers: &[(&str, &str)],
) -> (u16, HeaderMap, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .extension(auth::Scope {
            scheme: "https".into(),
            tailnet: true,
            signed_in,
            username: signed_in.then(|| "kabu".into()),
            ..auth::Scope::default()
        });
    for (name, value) in headers {
        request = request.header(*name, value.as_bytes());
    }
    let request = request.body(Body::empty()).unwrap();
    let reply = router()
        .with_state(app.clone())
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = reply.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (
        parts.status.as_u16(),
        parts.headers,
        String::from_utf8(body.to_vec()).unwrap(),
    )
}

#[test]
fn the_browser_gets_a_whitelisted_view_and_a_mistyped_home_is_off() {
    let app = App::for_test(HOME, &[]);
    let merged = merged(&app);
    let home = home_config(&app, &merged).unwrap();
    let pages: Vec<_> = rows(&home["nav"]).iter().map(|n| &n["cockpit"]).collect();
    assert_eq!(pages, ["/system/logs", ""]);
    assert_eq!(home["app_paths"], json!({"cockpit": "/x/"}));
    let ssot = ssot_facts(&app, &merged, &home);
    assert!(!ssot.to_string().contains("hush"), "{ssot}");
    assert_eq!(ssot["home"]["history_samples"], 120);
    assert_eq!(ssot["ports"], json!({"agent_pipe": 8700, "cockpit": 8300}));
    assert_eq!(ssot["units"], json!({"cockpit": "cockpit.service"}));
    assert_eq!(ssot["public_host"], "portal.example.org");
    assert_eq!(
        ssot["peers"],
        json!([{"node": "x570", "label": "", "backend": "windows-interop", "address": ""}])
    );
    assert_eq!(
        ssot["serve"]["routes"]["portal"],
        json!({"enabled": true, "proto": "https", "path": "/", "front_door": true, "upstream": "agent_pipe",
               "require_auth": true})
    );
    assert_eq!(
        ssot["nanokvm"],
        json!({"title": "AI Mode", "port": 5000, "embedded": true, "viewer_port": null, "devices": ["kvm-1"],
               "hdmi": {"capture_modes": ["1920x1080@60"], "preferred": "1920x1080@60", "video_modes": [], "passthrough_vrr": 0}})
    );
    assert_eq!(
        ssot["cluster"],
        json!({"workloads": {"open-webui": {"tailscale_service": "open-webui", "port_key": "open_webui", "class": "K-and-mo"}},
               "per_blade": {"cockpit": "this machine's own", "odd": ""}})
    );
    for (key, value) in [
        ("enabled", json!(false)),
        ("refresh_s", json!("15")),
        ("refresh_s", json!(0)),
        ("cache_s", json!(-1)),
        ("probe_timeout_s", json!(0)),
        ("probe_timeout_s", json!(31)),
        ("nav", json!([])),
        ("hosts_show_offline", json!(1)),
        ("lanes", Value::Null),
    ] {
        let mut merged = merged.clone();
        merged["portal"]["home"][key] = value;
        assert!(home_config(&app, &merged).is_none(), "{key}");
    }
}

#[test]
fn mesh_limits_out_of_range_give_the_shipped_ones() {
    let folder = tempfile::tempdir().unwrap();
    let vendor = folder.path().join("mios.toml");
    std::fs::write(&vendor, "[portal.home]\nmesh_limits = [60, 5]\n").unwrap();
    let vendor = vendor.to_str().unwrap();
    let bad = json!({"portal": {"home": {"mesh_limits": [600, 1]}}});
    let shipped = App::for_test("", &[("MIOS_VENDOR_TOML", vendor)]);
    assert_eq!(mesh_limits(&shipped, &bad), (60, 5));
    let none = App::for_test("", &[("MIOS_VENDOR_TOML", "/nonexistent")]);
    assert_eq!(mesh_limits(&none, &bad), (0, 2));
}

#[test]
fn boot_data_and_names_cannot_leave_their_place_in_the_page() {
    let boot = json!({"title": "Mi\u{e9}</script><script>&", "n": 3.0});
    let plain = plain_list(&[("a<b'".into(), "http://h/?a=1&b=\"2\"".into())]);
    let page = shell_html("<style>x</style>", "#282262", &boot, &plain);
    assert_eq!(page.matches("</script>").count(), 2);
    assert!(page.contains(
        r#"id="mh-boot">{"title":"Mi\u00e9\u003c/script\u003e\u003cscript\u003e\u0026","n":3.0}</script>"#
    ));
    assert!(page.contains("<title>Mi\u{e9}/scriptscript</title>"));
    assert!(page.contains(r##"<meta name="theme-color" content="#282262">"##));
    assert!(
        page.contains(r#"<li><a href="http://h/?a=1&amp;b=&quot;2&quot;">a&lt;b&#x27;</a></li>"#)
    );
    assert!(!shell_html("", "red;x", &boot, "").contains("theme-color"));
}

#[test]
fn only_pages_of_this_tailnet_or_the_public_host_are_admitted() {
    let (_tree, app) = install(HOME);
    let here = "mios-1.tail1234.ts.net";
    for origin in [
        "https://b550.tail1234.ts.net",
        "https://b550.tail1234.ts.net:8443",
        "HTTPS://Portal.example.org",
    ] {
        assert!(origin_allowed(&app, origin, here), "{origin}");
    }
    for origin in [
        "http://b550.tail1234.ts.net",
        "https://evil.example",
        "https://tail1234.ts.net",
        "https://xtail1234.ts.net",
        "https://b550.tail1234.ts.net.evil.example",
        "https://u:p@b550.tail1234.ts.net",
        "https://b550.tail1234.ts.net/x",
        "https://b550.tail1234.ts.net:99999",
        "https://.tail1234.ts.net",
        "null",
        "",
        "https://b550.other.ts.net",
        "https://sub.portal.example.org",
    ] {
        assert!(!origin_allowed(&app, origin, here), "{origin}");
    }
    // Without probes the name this request was served under gives the suffix, but never one that is too wide.
    *held(&app.part::<Cache>().facts) = None;
    let by_name = |origin, host| origin_allowed(&app, origin, host);
    assert!(by_name(
        "https://b550.tail9.ts.net",
        "mios-1.tail9.ts.net:443"
    ));
    assert!(!by_name("https://evil.ts.net", "mios-1.ts.net"));
    assert!(!by_name("https://evil.example.com", "mios-1.a.example.com"));
    let broken = json!({"tailnet": {"suffix": "net."}});
    let ssot = json!({"public_host": ""}).into();
    *held(&app.part::<Cache>().facts) = Some(Probed {
        at: 0.0,
        ssot,
        probes: broken.into(),
    });
    assert!(!by_name("https://evil.net", "localhost"));
}

#[tokio::test]
async fn every_route_asks_a_stranger_to_sign_in() {
    let (_tree, app) = install(HOME);
    for path in [
        "home.json",
        "home/desktops?host=x570",
        "home/stats",
        "home/wallpaper",
        "home.js",
    ] {
        let (status, _, body) = ask(&app, "GET", &format!("/portal/{path}"), false, &[]).await;
        assert_eq!(status, 401, "{path} {body}");
    }
    let (status, headers, _) = ask(&app, "GET", "/portal/classic", false, &[]).await;
    assert_eq!(
        (status, &headers["location"]),
        (303, &"/login".parse().unwrap())
    );
    let (status, headers, _) = ask(&app, "GET", "/portal/classic", true, &[]).await;
    assert_eq!((status, &headers["location"]), (303, &"/".parse().unwrap()));
}

#[tokio::test]
async fn the_quick_stats_are_counts_that_only_mesh_pages_can_read() {
    let (_tree, app) = install(HOME);
    let stats = "/portal/home/stats";
    let mesh = [
        ("origin", "https://b550.tail1234.ts.net"),
        ("host", "mios-1"),
    ];
    let (status, headers, body) = ask(&app, "GET", stats, true, &mesh).await;
    let mut body: Value = serde_json::from_str(&body).unwrap();
    assert!(body["ts"].take().is_i64());
    assert_eq!(status, 200);
    assert_eq!(
        body,
        json!({"object": STATS_OBJECT, "ts": null, "host": "mios-1", "cpu": 16, "cpu_ticks": [5, 10], "disk_pct": 93,
               "failed": 1, "containers": [1, 2], "desktops": 1})
    );
    assert_eq!(headers["access-control-allow-origin"], mesh[0].1);
    assert_eq!(headers["access-control-allow-credentials"], "true");
    assert_eq!(headers.get_all("vary").iter().count(), 1);
    let (status, headers, _) = ask(&app, "OPTIONS", stats, false, &mesh).await;
    assert_eq!(
        (status, &headers["access-control-max-age"]),
        (204, &"600".parse().unwrap())
    );
    let evil = [("origin", "https://evil.example"), ("host", "mios-1")];
    let (status, headers, _) = ask(&app, "OPTIONS", stats, true, &evil).await;
    assert_eq!(
        (status, &headers["vary"]),
        (403, &"Origin".parse().unwrap())
    );
    let (status, headers, _) = ask(&app, "GET", stats, true, &evil).await;
    assert_eq!(status, 200);
    assert!(!headers.contains_key("access-control-allow-origin"));
}

#[tokio::test]
async fn facts_name_the_person_and_the_address_that_asked() {
    let (_tree, app) = install(HOME);
    let through = [
        ("x-forwarded-host", "portal.example.org:443, x"),
        ("x-forwarded-proto", "https"),
    ];
    let (status, headers, body) = ask(&app, "GET", "/portal/home.json", true, &through).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (status, &headers["cache-control"]),
        (200, &"no-store".parse().unwrap())
    );
    assert_eq!(
        (&body["object"], &body["user"]),
        (&FACTS_OBJECT.into(), &"kabu".into())
    );
    assert_eq!(
        body["request"],
        json!({"host": "portal.example.org", "scheme": "https"})
    );
    assert_eq!(body["proxy_ports"], json!([8300]));
    // A host that is no ASCII is still the one that was asked, its bytes read as Latin-1.
    let foreign = [("x-forwarded-host", "\u{e9}.org")];
    let (_, _, body) = ask(&app, "GET", "/portal/home.json", true, &foreign).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["request"]["host"], "\u{c3}\u{a9}.org");
    let (status, _, body) = ask(&app, "GET", "/portal/home/desktops?host=nope", true, &[]).await;
    assert_eq!(
        (status, body.as_str()),
        (404, r#"{"error":"unknown host"}"#)
    );
    let (_tree, app) = install("");
    let (status, _, body) = ask(&app, "GET", "/portal/home.json", true, &[]).await;
    assert_eq!(
        (status, body.as_str()),
        (404, r#"{"error":"[portal.home] is disabled or invalid"}"#)
    );
}

#[tokio::test]
async fn the_script_is_revalidated_and_the_wallpaper_is_sandboxed() {
    let (tree, app) = install(HOME);
    let (_, headers, body) = ask(&app, "GET", "/portal/home.js", true, &[]).await;
    assert_eq!(
        (body.as_str(), &headers["content-type"]),
        ("run()", &"application/javascript".parse().unwrap())
    );
    let tag = headers["etag"].to_str().unwrap();
    assert_eq!(tag.len(), 34);
    let (status, _, body) = ask(
        &app,
        "GET",
        "/portal/home.js",
        true,
        &[("if-none-match", tag)],
    )
    .await;
    assert_eq!((status, body.as_str()), (304, ""));
    let wallpaper = "/portal/home/wallpaper";
    let (status, headers, _) = ask(&app, "GET", wallpaper, true, &[]).await;
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert_eq!(
        (status, policy.contains("; sandbox allow-scripts; ")),
        (200, true),
        "{policy}"
    );
    let file = tree
        .path()
        .join("usr/share/mios/branding/living-wallpaper.html");
    std::fs::write(&file, vec![b'x'; MAX_OUT + 1]).unwrap();
    assert_eq!(ask(&app, "GET", wallpaper, true, &[]).await.0, 404);
}

#[tokio::test]
async fn the_page_falls_back_to_a_plain_list_without_its_script() {
    let (tree, app) = install(HOME);
    let page = |signed_in: bool| {
        let app = app.clone();
        async move {
            let scope = auth::Scope {
                signed_in,
                tailnet: true,
                ..auth::Scope::default()
            };
            let request = Request::builder().header("host", "mios-1").extension(scope);
            let (request, _) = request.body(()).unwrap().into_parts();
            let reply = home_page(&app, &request).await;
            let status = reply.status().as_u16();
            let body = axum::body::to_bytes(reply.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8(body.to_vec()).unwrap())
        }
    };
    assert_eq!(page(false).await, (303, String::new()));
    let (status, body) = page(true).await;
    assert_eq!((status, body.contains("id=\"mh-boot\"")), (200, true));
    std::fs::remove_file(tree.path().join("usr/share/mios/portal/home.js")).unwrap();
    let (status, body) = page(true).await;
    assert_eq!((status, body.contains("mh-boot")), (200, false));
    assert!(body.contains("\">A&lt;b</a></li>"), "{body}");
}
