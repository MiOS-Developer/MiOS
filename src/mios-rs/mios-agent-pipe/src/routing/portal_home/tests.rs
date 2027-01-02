// AI-hint: Tests of the Portal home page and its data.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/portal_home.rs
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
    mesh_stats = true
    live_desktops = true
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

/// The App and the settings that this tree ships.
pub(super) fn shipped() -> (Arc<App>, Value) {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    let text = std::fs::read_to_string(format!("{root}/usr/share/mios/mios.toml")).unwrap();
    let app = App::for_test(&text, &[("MIOS_TOML_ROOT", root)]);
    let merged = merged(&app);
    (app, merged)
}

/// The rows of a test table, read into the types that the test takes.
pub(super) fn table<T: serde::de::DeserializeOwned>(rows: Value) -> Vec<T> {
    serde_json::from_value(rows).unwrap()
}

/// `value` at a JSON pointer whose table is there.
pub(super) fn set(settings: &mut Value, path: &str, value: Value) {
    let (table, key) = path.rsplit_once('/').unwrap();
    settings.pointer_mut(table).unwrap()[key] = value;
}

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
        "host": {"host": "mios-1", "cpu": 16, "mem_used_pct": 41, "cpu_ticks": [5, 10], "secret": 1},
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

/// (status, headers, body) for this person, "" for a stranger.
async fn ask(
    app: &Arc<App>,
    method: &str,
    path: &str,
    user: &str,
    headers: &[(&str, &str)],
) -> (u16, HeaderMap, String) {
    let scope = auth::Scope {
        scheme: "https".into(),
        tailnet: true,
        signed_in: !user.is_empty(),
        username: (!user.is_empty()).then(|| user.into()),
        ..auth::Scope::default()
    };
    let mut request = Request::builder().method(method).uri(path).extension(scope);
    for (name, value) in headers {
        request = request.header(*name, value.as_bytes());
    }
    let request = request.body(Body::empty()).unwrap();
    // The Portal's own router serves the page at / with `home_page`.
    let reply = if path == "/" {
        home_page(app, &request.into_parts().0).await
    } else {
        router()
            .with_state(app.clone())
            .oneshot(request)
            .await
            .unwrap()
    };
    let (parts, body) = reply.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    (parts.status.as_u16(), parts.headers, body)
}

#[test]
fn the_browser_gets_checked_settings_and_no_secret() {
    let app = App::for_test(HOME, &[]);
    let settings = merged(&app);
    let view =
        |merged: &Value| home_config(&app, merged).map(|home| ssot_facts(&app, merged, &home));
    let ssot = view(&settings).unwrap();
    assert!(!ssot.to_string().contains("hush"), "{ssot}");
    let seen: Vec<(String, Value)> = table(json! {[
        ["/home/nav/0/cockpit", "/system/logs"], ["/home/nav/1/cockpit", ""], ["/home/nav/2", null],
        ["/home/app_paths", {"cockpit": "/x/"}], ["/home/history_samples", 120], ["/home/probe_timeout_s", 3.0],
        ["/home/mesh_stats", true], ["/home/live_desktops", true],
        ["/ports", {"agent_pipe": 8700, "cockpit": 8300}],
        ["/port_categories", {"webui": {"members": ["cockpit"], "doc": "Pages"}}],
        ["/units", {"cockpit": "cockpit.service"}], ["/public_host", "portal.example.org"],
        ["/peers", [{"node": "x570", "label": "", "backend": "windows-interop", "address": ""}]],
        ["/serve/routes/portal", {"enabled": true, "proto": "https", "path": "/", "front_door": true, "upstream": "agent_pipe",
                                  "require_auth": true}],
        ["/nanokvm", {"title": "AI Mode", "port": 5000, "embedded": true, "viewer_port": null, "devices": ["kvm-1"],
            "hdmi": {"capture_modes": ["1920x1080@60"], "preferred": "1920x1080@60", "video_modes": [], "passthrough_vrr": 0}}],
        ["/cluster", {"workloads": {"open-webui": {"tailscale_service": "open-webui", "port_key": "open_webui", "class": "K-and-mo"}},
                      "per_blade": {"cockpit": "this machine's own", "odd": ""}}],
    ]});
    for (path, want) in seen {
        assert_eq!(ssot.pointer(&path).unwrap_or(&Value::Null), &want, "{path}");
    }
    // One changed setting, and what the browser then sees.
    let changed: Vec<(String, Value, String, Value)> = table(json! {[
        ["/nanokvm/enabled", false, "/nanokvm/devices", []],
        ["/quadlets/scope/user", [], "/units/code_server", "code.service"],
        ["/portal/home/mesh_stats", "yes", "/home/mesh_stats", false],
        ["/portal/home/mesh_limits", [30, 9], "/home/history_samples", 9],
    ]});
    for (path, value, seen, want) in changed {
        let mut settings = settings.clone();
        set(&mut settings, &path, value);
        assert_eq!(
            view(&settings).unwrap().pointer(&seen),
            Some(&want),
            "{path}"
        );
    }
    let mistyped: Vec<(String, Value)> = table(json! {[
        ["enabled", false], ["refresh_s", "15"], ["refresh_s", 0], ["cache_s", -1], ["probe_timeout_s", 0],
        ["probe_timeout_s", 31], ["nav", []], ["hosts_show_offline", 1], ["lanes", null],
    ]});
    for (key, value) in mistyped {
        let mut settings = settings.clone();
        settings["portal"]["home"][&key] = value.clone();
        assert_eq!(
            view(&settings),
            None,
            "a mistyped home is off: {key} = {value}"
        );
    }

    let folder = tempfile::tempdir().unwrap();
    let vendor = folder.path().join("mios.toml");
    std::fs::write(&vendor, "[portal.home]\nmesh_limits = [60, 5]\n").unwrap();
    let vendor = App::for_test("", &[("MIOS_VENDOR_TOML", vendor.to_str().unwrap())]);
    let none = App::for_test("", &[("MIOS_VENDOR_TOML", "/nonexistent")]);
    let limits: Vec<(Value, bool, Value)> = table(json! {[
        [[600, 120], true, [600, 120]], [[600], true, [60, 5]], [[600, 1], true, [60, 5]], [[-1, 120], true, [60, 5]],
        [[600, "120"], true, [60, 5]], [[90000, 120], true, [60, 5]], ["600,120", true, [60, 5]],
        [[600.5, 120], true, [60, 5]], [[true, 120], true, [60, 5]], [[600, 1], false, [0, 2]], [null, false, [0, 2]],
    ]});
    for (limits, shipped, want) in limits {
        let merged = json!({"portal": {"home": {"mesh_limits": limits}}});
        let got = mesh_limits(if shipped { &vendor } else { &none }, &merged);
        assert_eq!(json!(got), want, "mesh_limits {limits}, shipped {shipped}");
    }

    // Boot data and names cannot leave their place in the page.
    let boot = json!({"title": "Mi\u{e9}</script><script>&", "n": 3.0});
    let plain = plain_list(&[("a<b'".into(), "http://h/?a=1&b=\"2\"".into())]);
    let page = shell_html("<style>x</style>", "#282262", &boot, &plain);
    assert_eq!(page.matches("</script>").count(), 2, "{page}");
    // The window's size is set once, before the script that measures it.
    let (before, after) = page
        .split_once(portal_assets::INSTALLED_WINDOW_HEAD)
        .unwrap();
    assert!(before.ends_with("<style>x</style>") && after.starts_with("</head>"));
    assert!(!after.contains(portal_assets::INSTALLED_WINDOW_HEAD));
    for part in [
        r#"id="mh-boot">{"title":"Mi\u00e9\u003c/script\u003e\u003cscript\u003e\u0026","n":3.0}</script>"#,
        "<title>Mi\u{e9}/scriptscript</title>",
        r#"name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover""#,
        r##"<meta name="theme-color" content="#282262">"##,
        "<style>x</style>",
        r#"<script src="/portal/home.js" defer></script>"#,
        r#"<li><a href="http://h/?a=1&amp;b=&quot;2&quot;">a&lt;b&#x27;</a></li>"#,
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    assert!(
        !shell_html("", "red;x", &boot, "").contains("theme-color"),
        "a colour that is no hex"
    );

    // ---- the settings this tree ships make a whole Portal
    let (app, mut settings) = shipped();
    set(&mut settings, "/identity/default_password", "hush".into());
    set(&mut settings, "/ports/ssh", 8101.into());
    let private: Vec<(String, Value)> = table(json! {[
        ["ssh_port", 2222], ["ssh_user", "hush"], ["mesh_identity_file", "hush"],
        ["peers", [{"node": "x570", "label": "X570", "backend": "windows-interop", "identity_file": "/hush/id",
                    "known_hosts_file": "/hush/known", "address": "100.64.0.102"}]],
    ]});
    for (key, value) in private {
        settings["terminal"]["sessions"][&key] = value;
    }
    let home = home_config(&app, &settings).unwrap();
    let ssot = ssot_facts(&app, &settings, &home);
    let text = ssot.to_string();
    for secret in
        "hush auth_probe_paths credential identity_file known_hosts ssh_user config_path 2222"
            .split(' ')
    {
        assert!(!text.contains(secret), "{secret}");
    }

    let ids: Vec<_> = rows(&home["nav"])
        .iter()
        .map(|n| str_of(&n["id"]))
        .collect();
    assert_eq!(
        ids.join(" "),
        "home chat overview services storage network logs accounts updates terminals files desktops apps models settings"
    );
    let listed: Vec<_> = rows(&home["nav"])
        .iter()
        .flat_map(|n| rows(&n["services"]))
        .map(str_of)
        .collect();
    let once: BTreeSet<_> = listed.iter().collect();
    assert_eq!(
        once.len(),
        listed.len(),
        "a service lives on one page: {listed:?}"
    );
    for key in listed
        .iter()
        .copied()
        .chain(rows(&home["pins"]).iter().map(str_of))
    {
        assert!(
            ssot["ports"][key].is_i64(),
            "pages and pins name [ports] keys: {key}"
        );
    }
    let urls = str_map(&ssot["urls"]);
    let apps = probes::app_probe_targets(&ssot, &urls);
    for (key, ..) in &apps {
        assert!(
            listed.contains(&key.as_str()),
            "every web app has a page: {key}"
        );
    }
    let asked = |key: &str| apps.iter().find(|app| app.0 == key);
    assert_eq!(asked("guacamole_web").unwrap().3, "/guacamole/");
    assert_eq!(asked("cockpit").unwrap().1, "https");
    for hidden in ["agent_pipe", "llm_light", "chrome_cdp"] {
        assert_eq!(asked(hidden), None, "{hidden}");
    }
    // It runs under a person's own systemd, so only its page is asked.
    assert!(asked("code_server").is_some() && ssot["units"]["code_server"].is_null());
    assert!(home["cache_s"].as_i64() < home["refresh_s"].as_i64());
    assert!(rows(&home["hide_apps"]).contains(&"portal".into()));
    let route = &settings["tailscale"]["serve"]["routes"]["portal"];
    let kvm = &settings["nanokvm"];
    let ai = &kvm["ai_mode"];
    let seen: Vec<(String, Value)> = table(json! {[
        ["/home/app_paths/guacamole_web", "/guacamole/"], ["/home/mesh_stats", true], ["/home/live_desktops", true],
        ["/home/shared_links", null], ["/home/history_samples", settings["portal"]["home"]["mesh_limits"][1]],
        ["/ports/ssh", 8101], ["/ports/tailnet_https", 443],
        ["/peers", [{"node": "x570", "label": "X570", "backend": "windows-interop", "address": "100.64.0.102"}]],
        ["/serve/routes/portal", {"enabled": route["enabled"], "proto": "https", "path": "/", "front_door": true,
                                  "upstream": route["upstream"], "require_auth": true}],
        ["/serve/routes/open_webui/require_auth", true], ["/services/items/open-webui/routes", ["open_webui"]],
        ["/cluster/workloads/open-webui/tailscale_service", "open-webui"],
        ["/cluster/workloads/portal/port_key", "portal_tailnet"],
        ["/nanokvm", {"title": ai["title"], "port": ai["port"], "embedded": ai["embedded"], "viewer_port": kvm["viewer"]["port"],
                      "devices": kvm["devices"], "hdmi": {
            "capture_modes": kvm["hdmi"]["capture_modes"], "preferred": kvm["hdmi"]["preferred"],
            "video_modes": kvm["hdmi"]["video_modes"], "passthrough_vrr": kvm["hdmi"]["passthrough_vrr"]}}],
    ]});
    for (path, want) in seen {
        assert_eq!(ssot.pointer(&path).unwrap_or(&Value::Null), &want, "{path}");
    }
    assert!(ssot["port_categories"]["webui"]["members"].is_array());
    assert!(ssot["cluster"]["per_blade"]["cockpit"].is_string());
    let user = str_of(&ssot["units"]["user_session"]);
    assert!(user.is_empty() || user.contains("${"), "{user}");
    let miosd = desktops::program(&settings, &settings["terminal"]["sessions"]["program"]);
    assert_eq!(miosd, "/usr/bin/miosd");

    let style = &settings["theme"]["portal_style"];
    let boot = boot_payload(&app, &home, "mios", "mios-1", &settings);
    let first =
        json!({"id": "home", "label": "Home", "group": "", "services": ["searxng"], "cockpit": ""});
    assert_eq!(boot["nav"][0], first);
    assert_eq!([&boot["user"], &boot["host"]], ["mios", "mios-1"]);
    assert_eq!(
        boot["style"].to_string(),
        style.to_string(),
        "every style key, in its order"
    );
    assert_eq!(
        [&boot["style"]["warn_at_pct"], &boot["style"]["bad_at_pct"]],
        [90, 95]
    );
    assert_eq!([&boot["style"]["gap_px"], &boot["phone_max_px"]], [16, 760]);
    assert_eq!(boot.get("style_stale"), None);
    // Installed settings older than the Portal: the page gets the style it was built with, and says so.
    let old = App::for_test(
        "[theme]\nmode = \"dark\"",
        &[(
            "MIOS_TOML_ROOT",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."),
        )],
    );
    let boot = boot_payload(&old, &home, "", "", &merged(&old));
    assert_eq!(boot["style"].to_string(), style.to_string());
    let keys: Vec<_> = entries(style).map(|(key, _)| key).collect();
    assert_eq!(boot["style_stale"]["missing"], json!(keys));
    assert!(
        str_of(&boot["style_stale"]["file"]).ends_with("mios.toml"),
        "{}",
        boot["style_stale"]
    );
}

/// The host, the tailnet's suffix, the origins admitted and the origins refused.
type StatsPages = (String, Option<String>, Vec<String>, Vec<String>);

#[tokio::test]
async fn each_route_answers_only_whom_it_should() {
    let (tree, app) = install(HOME);
    let json_of = |body: &str| serde_json::from_str::<Value>(body).unwrap();

    // ---- which pages may read the quick stats
    let planted = held(&app.part::<Cache>().facts).clone().unwrap();
    // The name served under, the suffix the probes gave, the pages admitted and those refused.
    let pages: Vec<StatsPages> = table(json! {[
        ["mios-1.tail1234.ts.net", "tail1234.ts.net.", [
            "https://b550.tail1234.ts.net", "https://b550.tail1234.ts.net:8443", "https://portal.tail1234.ts.net",
            "HTTPS://Portal.example.org"
        ], [
            "http://b550.tail1234.ts.net", "https://evil.example", "https://tail1234.ts.net", "https://xtail1234.ts.net",
            "https://b550.tail1234.ts.net.evil.example", "https://u:p@b550.tail1234.ts.net", "https://b550.tail1234.ts.net/x",
            "https://b550.tail1234.ts.net:99999", "https://.tail1234.ts.net", "null", "", "https://b550.other.ts.net",
            "https://sub.portal.example.org"
        ]],
        // Without probes the name this request was served under gives the suffix, but never one that is too wide.
        ["mios-1.tail9.ts.net:443", null, ["https://b550.tail9.ts.net"], ["https://b550.tail1234.ts.net"]],
        ["localhost", null, [], ["https://a.b.ts.net"]],
        ["mios-1.ts.net", null, [], ["https://evil.other.ts.net", "https://evil.ts.net"]],
        ["mios-1.a.example.com", null, [], ["https://evil.example.com", "https://evil.a.example.com"]],
        ["localhost", "net.", [], ["https://evil.net"]],
        ["b550.tail1234.ts.net", "net.", ["https://b550.tail1234.ts.net"], []],
    ]});
    for (host, suffix, admitted, others) in pages {
        *held(&app.part::<Cache>().facts) = suffix.as_ref().map(|suffix| Probed {
            probes: json!({"tailnet": {"suffix": suffix}}).into(),
            ..planted.clone()
        });
        for (origins, want) in [(admitted, true), (others, false)] {
            for origin in origins {
                let got = origin_allowed(&app, &origin, &host);
                assert_eq!(got, want, "{origin} at {host}, tailnet {suffix:?}");
            }
        }
    }
    *held(&app.part::<Cache>().facts) = Some(planted);

    // ---- strangers
    let mesh = [
        ("origin", "https://b550.tail1234.ts.net"),
        ("host", "mios-1"),
    ];
    let evil = [("origin", "https://evil.example"), ("host", "mios-1")];
    let strangers: Vec<(String, bool, u16, String)> = table(json! {[
        ["/portal/home.json", false, 401, r#"{"error":"auth required"}"#],
        ["/portal/home/desktops?host=x570", false, 401, r#"{"error":"auth required"}"#],
        ["/portal/home/stats", false, 401, r#"{"error":"sign in to the MiOS Portal first","signin":true}"#],
        ["/portal/home/stats", true, 401, r#"{"error":"sign in to the MiOS Portal first","signin":true}"#],
        ["/portal/home/wallpaper", false, 401, "auth required"], ["/portal/home.js", false, 401, "auth required"],
        ["/portal/classic", false, 303, ""], ["/", false, 303, ""],
    ]});
    for (path, from_mesh, status, says) in strangers {
        let from = if from_mesh { &mesh[..] } else { &[] };
        let (got, sent, body) = ask(&app, "GET", &path, "", from).await;
        assert_eq!((got, body), (status, says), "{path}");
        let sent = |name: &str| sent.get(name).map(|value| value.to_str().unwrap());
        let to = (status == 303).then_some("/login");
        assert_eq!(sent("location"), to, "{path}");
        // Another Portal of the mesh can then say: sign in there.
        let origin = from_mesh.then_some(mesh[0].1);
        assert_eq!(sent("access-control-allow-origin"), origin, "{path}");
    }
    let (status, headers, _) = ask(&app, "GET", "/portal/classic", "kabu", &[]).await;
    assert_eq!(
        (status, &headers["location"]),
        (303, &HeaderValue::from_static("/"))
    );

    // ---- the quick stats
    let stats = "/portal/home/stats";
    let counts = json!({"object": STATS_OBJECT, "ts": null, "host": "mios-1", "cpu": 16, "mem_used_pct": 41, "cpu_ticks": [5, 10],
                        "disk_pct": 93, "failed": 1, "containers": [1, 2], "desktops": 1});
    let changed = install(&HOME.replace("[600, 120]", "[30, 9]"));
    let own = json!({"access-control-allow-origin": mesh[0].1, "access-control-allow-credentials": "true"});
    let asked: Vec<(String, bool, String, bool, u16, Value)> = table(json! {[
        ["a mesh page", false, "GET", true, 200, {"cache-control": "no-store"}],
        ["another page", false, "GET", false, 200, {"cache-control": "no-store"}],
        ["a mesh page's preflight", false, "OPTIONS", true, 204, {"access-control-allow-methods": "GET", "access-control-max-age": "600"}],
        ["another configured time", true, "OPTIONS", true, 204, {"access-control-allow-methods": "GET", "access-control-max-age": "30"}],
        ["another page's preflight", false, "OPTIONS", false, 403, {}],
    ]});
    for (label, other, method, from_mesh, status, mut want) in asked {
        let app = if other { &changed.1 } else { &app };
        let user = if method == "GET" { "kabu" } else { "" };
        let from = if from_mesh { &mesh } else { &evil };
        let (got, headers, body) = ask(app, &method, stats, user, from).await;
        assert_eq!(got, status, "{label}");
        want["vary"] = "Origin".into();
        if from_mesh {
            want.as_object_mut()
                .unwrap()
                .extend(own.as_object().unwrap().clone());
        }
        for name in
            "vary cache-control access-control-allow-origin access-control-allow-credentials \
                     access-control-allow-methods access-control-max-age"
                .split_whitespace()
        {
            let sent: Vec<_> = headers
                .get_all(name)
                .iter()
                .map(|v| v.to_str().unwrap())
                .collect();
            assert_eq!(sent.join("|"), str_of(&want[name]), "{label}: {name}");
        }
        if status == 200 {
            let mut body = json_of(&body);
            assert!(body["ts"].take().is_i64(), "{label}");
            assert_eq!(body, counts, "{label}");
        }
    }

    // ---- the facts name the person and the address that asked
    let through = [
        ("x-forwarded-host", "portal.example.org:443, x"),
        ("x-forwarded-proto", "https"),
    ];
    for (user, headers, host, scheme) in [
        ("kabu", &through[..], "portal.example.org", "https"),
        // A host that is no ASCII is still the one that was asked, its bytes read as Latin-1.
        (
            "gaboo",
            &[("x-forwarded-host", "\u{e9}.org")],
            "\u{c3}\u{a9}.org",
            "https",
        ),
        (
            "kabu",
            &[("host", "100.64.0.1"), ("x-forwarded-proto", "http")],
            "100.64.0.1",
            "http",
        ),
    ] {
        let (status, headers, body) = ask(&app, "GET", "/portal/home.json", user, headers).await;
        let body = json_of(&body);
        assert_eq!(
            (status, &headers["cache-control"]),
            (200, &HeaderValue::from_static("no-store")),
            "{host}"
        );
        assert_eq!(
            [&body["object"], &body["user"]],
            [FACTS_OBJECT, user],
            "{host}"
        );
        assert_eq!(body["request"], json!({"host": host, "scheme": scheme}));
        assert_eq!(body["proxy_ports"], json!([8300]), "{host}");
        assert_eq!(
            body["probes"]["host"]["secret"], 1,
            "the probes are still the cached ones: {host}"
        );
    }
    let facts = || {
        held(&app.part::<Cache>().facts)
            .as_ref()
            .map(|probed| probed.at)
    };
    held(&app.part::<Cache>().facts).as_mut().unwrap().at -= 11.0;
    let old = facts().unwrap();
    let mut read = Vec::new();
    for _ in 0..2 {
        ask(&app, "GET", "/portal/home.json", "kabu", &[]).await;
        read.push(facts().unwrap());
    }
    assert!(
        read[0] > old && read[0] == read[1],
        "probes older than cache_s are read again, once: {old} {read:?}"
    );

    let bare = install("");
    let style = portal_glass::style_tokens(&bare.1, &json!({}));
    assert_eq!(style, json!({}), "no settings and no build snapshot");
    for (label, app, path, want) in [
        (
            "an unknown machine",
            &app,
            "/portal/home/desktops?host=nope",
            r#"{"error":"unknown host"}"#,
        ),
        (
            "no home",
            &bare.1,
            "/portal/home.json",
            r#"{"error":"[portal.home] is disabled or invalid"}"#,
        ),
    ] {
        let (status, _, body) = ask(app, "GET", path, "kabu", &[]).await;
        assert_eq!((status, body.as_str()), (404, want), "{label}");
    }

    // ---- the script is revalidated and the wallpaper is sandboxed
    let script = "/portal/home.js";
    let (_, headers, body) = ask(&app, "GET", script, "kabu", &[]).await;
    assert_eq!(
        (body.as_str(), &headers["content-type"]),
        ("run()", &HeaderValue::from_static("application/javascript"))
    );
    let tag = headers["etag"].to_str().unwrap();
    assert_eq!(tag.len(), 34);
    for (tag, want) in [(tag, (304, "")), ("\"other\"", (200, "run()"))] {
        let (status, _, body) = ask(&app, "GET", script, "kabu", &[("if-none-match", tag)]).await;
        assert_eq!((status, body.as_str()), want, "{tag}");
    }
    let wallpaper = "/portal/home/wallpaper";
    let (status, headers, body) = ask(&app, "GET", wallpaper, "kabu", &[]).await;
    assert_eq!((status, body.as_str()), (200, "<p>w"));
    assert_eq!(headers["cache-control"], "private, no-store");
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert!(
        policy.contains("; sandbox allow-scripts; ") && policy.contains("frame-ancestors 'self'"),
        "{policy}"
    );
    assert!(!policy.contains("allow-same-origin"), "{policy}");
    let shared = tree.path().join("usr/share/mios");
    std::fs::write(
        shared.join("branding/living-wallpaper.html"),
        vec![b'x'; MAX_OUT + 1],
    )
    .unwrap();
    assert_eq!(
        ask(&app, "GET", wallpaper, "kabu", &[]).await.0,
        404,
        "a wallpaper that is too large"
    );

    // ---- the page: a plain list without JavaScript, without its script and without its settings
    for (label, app, whole) in [
        ("whole", &app, true),
        ("no settings", &bare.1, false),
        ("no script", &app, false),
    ] {
        if label == "no script" {
            std::fs::remove_file(shared.join("portal/home.js")).unwrap();
        }
        let (status, _, body) = ask(app, "GET", "/", "kabu", &[("host", "mios-1")]).await;
        assert_eq!(
            (status, body.contains("id=\"mh-boot\"")),
            (200, whole),
            "{label}"
        );
        assert_eq!(
            body.contains(r#"<script src="/portal/home.js" defer></script>"#),
            whole,
            "{label}"
        );
        let list = body.split_once("<noscript>").map_or(&*body, |(_, rest)| {
            rest.split("</noscript>").next().unwrap()
        });
        assert!(
            list.contains("<li><a href=\"http") && list.contains("\">A&lt;b</a></li>"),
            "{label}: {body}"
        );
    }
}

#[tokio::test]
async fn this_machines_desktop_is_shown_by_named_mesh_portals_only() {
    let blade = json!(["tag:mios-blade"]);
    let mut ssot = json!({"host_tags": blade, "services": {"items": {
        "portal": {"enabled": false, "routes": ["portal"]}, "forge": {"enabled": true, "routes": ["forge_http"]}}}});
    let net = |suffix: &str| {
        json!({"suffix": suffix, "self": {"name": "B550", "dns_name": "Mios-b550.tail1.ts.net.", "tags": blade},
               "peers": [{"dns_name": "mios-ps5.tail1.ts.net", "tags": ["tag:x", "tag:mios-blade"]},
                         {"dns_name": "iphone.tail1.ts.net", "tags": []}, {"dns_name": "guest.tail1.ts.net", "tags": ["tag:guest"]},
                         {"dns_name": "x.other.ts.net", "tags": blade}, {"dns_name": "x.eviltail1.ts.net", "tags": blade},
                         {"dns_name": "tail1.ts.net", "tags": blade}, {"dns_name": "", "tags": blade},
                         {"dns_name": "a;b.tail1.ts.net", "tags": blade}, {"dns_name": "*.tail1.ts.net", "tags": blade}]})
    };
    // The shared name counts also on a machine that does not serve it itself: another one does.
    let mesh = [
        "https://mios-b550.tail1.ts.net",
        "https://mios-ps5.tail1.ts.net",
        "https://portal.tail1.ts.net",
    ];
    for (suffix, want) in [
        ("tail1.ts.net", &mesh[..]),
        (".Tail1.TS.net.", &mesh),
        ("", &[]),
        ("ts.net", &[]),
        (".ts.net", &[]),
        ("tail1.example.com", &[]),
        ("*.ts.net", &[]),
        ("a b.ts.net", &[]),
    ] {
        assert_eq!(portal_origins(&ssot, &net(suffix)), want, "{suffix}");
    }
    assert!(portal_origins(&ssot, &Value::Null).is_empty(), "no tailnet");
    ssot["host_tags"] = json!([]);
    let tagless = portal_origins(&ssot, &net("tail1.ts.net"));
    assert_eq!(tagless, mesh[2..], "no tag names a machine");

    // Known facts are used whatever their age; this machine answers to each of its names.
    let (_tree, app) = install(HOME);
    ssot["host_tags"] = blade.clone();
    *held(&app.part::<Cache>().facts) = Some(Probed {
        at: 0.0,
        ssot: ssot.into(),
        probes: json!({"tailnet": net("tail1.ts.net")}).into(),
    });
    let place = desktop_place(&app, &json!({"guacamole": {"self_name": "Front"}})).await;
    assert_eq!(place.parents, mesh);
    for name in ["front", "b550", "mios-b550"] {
        assert!(place.names.contains(name), "{name}: {:?}", place.names);
    }
    assert!(!place.names.contains(""));
}
