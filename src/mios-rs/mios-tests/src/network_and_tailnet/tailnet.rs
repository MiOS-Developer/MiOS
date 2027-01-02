// AI-hint: Tests of what the shipped settings publish on the tailnet: the services and their ports, the Portal's login probes and the read-only agent share. The program itself is tested in its own module.
// AI-related: src/mios-rs/mios-tests/src/network_and_tailnet.rs, src/mios-rs/mios-runtime/src/port/mios_tailscale_sync.rs, usr/share/mios/mios.toml, usr/lib/systemd/system/mios-agent-share.service, usr/lib/mios/agent-pipe/server.py
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt,
    path::Path,
};

/// Agent-pipe routes that answer without a login on purpose; the Portal's route probes every other one.
const PUBLIC: [&str; 24] = [
    "/login",
    "/portal/login",
    "/portal/logout",
    "/sw.js",
    "/.well-known/oauth-authorization-server",
    "/portal/second-step",
    "/portal/register",
    "/portal/authorize",
    "/portal/token",
    "/portal/icon.svg",
    "/portal/icon-192.png",
    "/portal/icon-512.png",
    "/portal/manifest.webmanifest",
    "/portal/xterm.js",
    "/portal/xterm.css",
    "/portal/addon-fit.js",
    "/portal/icon-maskable.svg",
    "/portal/icon-monochrome.svg",
    "/portal/offline",
    "/portal/glass.css",
    "/portal/osk.js",
    "/.well-known/agntcy-manifest.json",
    "/passport/public-key",
    "/passport/verify",
];

fn strings(list: &'static toml::Value) -> BTreeSet<&'static str> {
    let list = list.as_array().unwrap().iter();
    list.map(|one| one.as_str().unwrap()).collect()
}

fn set<const N: usize>(names: [&'static str; N]) -> BTreeSet<&'static str> {
    names.into()
}

/// The [tailscale.services.*] tables.
fn services() -> BTreeMap<&'static str, &'static toml::Table> {
    let all = setting(&["tailscale", "services"]).as_table().unwrap();
    all.iter()
        .filter_map(|(name, one)| Some((name.as_str(), one.as_table()?)))
        .collect()
}

/// mios-tailscale-sync on the shipped settings, with this host file and no operator.
fn sync(host: &Path) -> Run {
    let run = miosd("mios-tailscale-sync")
        .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
        .env("MIOS_HOST_TOML", host);
    let folders = ["VENDOR_TOML_D", "HOST_TOML_D", "USER_TOML", "USER_TOML_D"];
    folders.iter().fold(run, |run, name| {
        run.env(&format!("MIOS_{name}"), "/nonexistent")
    })
}

type Routes = BTreeSet<(String, String)>;

/// Every (method, path) the agent-pipe registers.
fn pipe_routes() -> Routes {
    let route = Regex::new(
        r#"\.(get|post|put|delete|patch|head|options|api_route|websocket|add_api_route|add_websocket_route)\(\s*"(/[^"]*)""#,
    );
    let route = route.unwrap();
    files(r"^usr/lib/mios/agent-pipe/.*\.py$")
        .into_iter()
        .filter(|path| !path.contains("/tests/") && !path.contains("/test_"))
        .flat_map(|path| route.captures_iter(text(path)))
        .map(|found| {
            let method = if found[1].contains("websocket") {
                "websocket"
            } else {
                &found[1]
            };
            (method.to_owned(), found[2].to_owned())
        })
        .collect()
}

/// The quoted paths of an assignment in server.py.
fn auth_paths(name: &str, end: &str) -> BTreeSet<&'static str> {
    let server = text("usr/lib/mios/agent-pipe/server.py");
    let from = server.split_once(&format!("\n{name} = ")).unwrap().1;
    let quoted = from.split_once(end).unwrap().0.split('"');
    quoted.skip(1).step_by(2).collect()
}

/// The routes a front door with these probes would publish unchecked.
fn unprobed(routes: &Routes, probes: &BTreeSet<&str>) -> Vec<String> {
    let gated = auth_paths("_AUTH_GATED_PREFIXES", ")");
    let open = auth_paths("_AUTH_OPEN_PATHS", "})");
    let parameter = Regex::new(r"\{[^}]+\}").unwrap();
    let routes = routes.iter().filter(|(method, path)| {
        let path = path.as_str();
        if open.contains(path) || PUBLIC.contains(&path) {
            return false;
        }
        let concrete = parameter.replace_all(path, "0").into_owned();
        let has = |kind: &str| probes.contains(format!("{kind}{concrete}").as_str());
        // The HTTP gate never sees a websocket, so each one has its own probe.
        if method == "websocket" {
            return !has("ws:");
        }
        // One probe under a gated prefix proves the gate.
        match gated.iter().find(|prefix| path.starts_with(**prefix)) {
            Some(prefix) => !probes
                .iter()
                .any(|probe| probe.starts_with(prefix) && !open.contains(probe)),
            None => !has("") && !(method == "post" && has("post:")),
        }
    });
    routes
        .map(|(method, path)| format!("{method} {path}"))
        .collect()
}

pub(super) const CASES: &[Case] = &[
    ("the tailnet policy covers every shipped service", || {
        let policy = sync(Path::new("/nonexistent")).args(["--policy"]).ok()?;
        let policy = &policy[policy.find('{').unwrap()..=policy.rfind('}').unwrap()];
        let policy: Value = serde_json::from_str(policy)?;
        let mut defined = BTreeMap::new();
        for one in policy["serviceDefinitions"].as_array().unwrap() {
            let name = one["name"].as_str().unwrap().strip_prefix("svc:").unwrap();
            defined.insert(name, one);
        }
        let shipped = services();
        assert!(defined.keys().eq(shipped.keys()), "{defined:?}");
        // A tailnet can define ten services: an eleventh never gets its name.
        assert!(shipped.len() <= 10);
        let tags = json!(strings(setting(&["tailscale", "services", "host_tags"])));
        for (name, one) in &shipped {
            assert_eq!(one["enabled"].as_bool(), Some(true), "{name}");
            assert!(
                !one.contains_key("hosts"),
                "{name} is held to some machines"
            );
            assert_eq!(
                policy["autoApprovers"]["services"][format!("svc:{name}")],
                tags
            );
            // Only a cluster workload replicates its data.
            let data = defined[name]["data"].as_str().unwrap();
            let known = match data {
                "replicated" => setting(&["k3s", "workloads"]).get(name).is_some(),
                data => ["stateless", "per-host", "pinned"].contains(&data),
            };
            assert!(known, "{name}: {data}");
        }
        let shared = defined.iter().filter(|one| one.1["data"] == "replicated");
        let shared: Vec<_> = shared.map(|one| *one.0).collect();
        assert_eq!(shared, ["agent-share", "guacamole"], "whose data is shared");
        assert_eq!(
            policy["autoApprovers"]["services"]
                .as_object()
                .unwrap()
                .len(),
            shipped.len()
        );
        // Tailscale uses a machine only when it has every port the tailnet declares for the name.
        let ports = json!(["tcp:443", "tcp:8178", "tcp:8179", "tcp:8510", "tcp:8800"]);
        assert_eq!(defined["ai"]["ports"], ports);
        // Terminals, an IDE and consoles: only the tailnet's owner reaches them unasked.
        for grant in policy["grants"].as_array().unwrap() {
            for from in grant["src"].as_array().unwrap() {
                let from = from.as_str().unwrap();
                assert!(
                    from == "autogroup:owner" || from.starts_with("tag:"),
                    "{grant}"
                );
            }
        }
        // What each name carries, `ports` included.
        let routes = setting(&["tailscale", "serve", "routes"]);
        let mut published = BTreeSet::new();
        for (name, one) in &defined {
            let comment = one["comment"].as_str().unwrap();
            for route in comment.strip_prefix("endpoints: ").unwrap().split(", ") {
                published.insert(routes[route]["upstream"].as_str().unwrap());
                let login = routes[route]
                    .get("require_auth")
                    .and_then(toml::Value::as_bool);
                assert!(
                    *name != "ai" || login == Some(true),
                    "MiOS AI answers {route} without a login"
                );
            }
        }
        // A loopback bind is the access control of these: only what its comment sends to the tailnet goes there.
        let table = text("usr/share/mios/mios.toml")
            .split_once("\n[ports]\n")
            .unwrap()
            .1;
        let private: BTreeSet<&str> = table
            .lines()
            .take_while(|line| !line.starts_with('['))
            .filter(|line| line.contains("LOOPBACK only") && !line.contains("tailnet via"))
            .filter_map(|line| Some(line.split_once('=')?.0.trim()))
            .collect();
        assert!(private.contains("mcp"), "the scan of [ports] sees nothing");
        assert!(published.is_disjoint(&private), "{published:?} {private:?}");
        // Open WebUI and the Portal are published from the listeners that ask for the login; the
        // large model, the lanes, search and speech ask for none.
        assert!(published.is_disjoint(&set([
            "open_webui",
            "agent_pipe",
            "llm_light",
            "llm_heavy",
            "cpu_node",
            "searxng",
            "whisper",
            "piper",
        ])));
        assert!(published.is_superset(&set([
            "open_webui_tailnet",
            "forge_http",
            "portal_tailnet",
            "cockpit",
            "code_server",
            "mcp_gateway",
        ])));
        Ok(())
    }),
    ("no shared name carries a route without a login", || {
        let open = strings(setting(&["tailscale", "services", "open_routes"]));
        let routes = setting(&["tailscale", "serve", "routes"])
            .as_table()
            .unwrap();
        let shipped = services();
        for (name, one) in &shipped {
            for route in strings(&one["routes"]) {
                let login = routes[route]
                    .get("require_auth")
                    .and_then(toml::Value::as_bool);
                assert!(
                    login == Some(true) || open.contains(route),
                    "{name}: {route}"
                );
            }
        }
        assert_eq!(
            strings(&shipped["ai"]["routes"]),
            set(["portal", "mcp_gateway"])
        );
        assert_eq!(
            strings(&shipped["agent-share"]["routes"]),
            set(["agent_share"])
        );
        assert!(!shipped.contains_key("llm-heavy"));
        for (name, route) in routes {
            // A folder handler would run in the root daemon, which follows links.
            assert!(route.get("dir").is_none(), "{name} is a folder");
            assert_ne!(route["upstream"].as_str(), Some("agent_pipe"), "{name}");
        }
        let unit = setting(&["units", "mios-tailscale-sync.service", "Unit"]);
        assert!(
            unit.get("ConditionVirtualization").is_none(),
            "a WSL guest hosts nothing"
        );
        Ok(())
    }),
    (
        "the settings page has a switch for every shipped service",
        || {
            if !installed("node") {
                return skip("no node");
            }
            let script = r##"
            const at = process.cwd() + "/usr/";
            const toml = await import(at + "lib/mios/ts/portal/toml.ts");
            const settings = await import(at + "lib/mios/ts/portal/settings.ts");
            const shipped = (await import("node:fs")).readFileSync(at + "share/mios/mios.toml", "utf8");
            const model = settings.makeModel(shipped, toml.parseToml(shipped), null);
            const page = (path) => settings.settingsPage(model, "#", toml.pathId(path), "", -1);
            for (const name of process.argv.slice(1)) {
                const path = ["tailscale", "services", name, "enabled"];
                const mark = 'data-field="' + toml.pathId(path).replace(/"/g, "&quot;") + '"';
                if ((page(path.slice(0, 3)) + page(path.slice(0, 2))).includes(mark)) console.log(name);
            }"##;
            let shipped = services();
            let shown = run("node")
                .args([
                    "--no-warnings",
                    "--input-type=module",
                    "-e",
                    script,
                    "--",
                    "no-such-service",
                ])
                .args(shipped.keys())
                .ok()?;
            assert!(shown.lines().eq(shipped.keys().copied()), "{shown}");
            Ok(())
        },
    ),
    (
        "every agent-pipe route behind the Portal is probed for its login",
        || {
            let routes = pipe_routes();
            let portal = setting(&["tailscale", "serve", "routes", "portal", "auth_probe_paths"]);
            let probes = strings(portal);
            let own = |rows: &[(&str, &str)]| -> Routes {
                let rows = rows.iter();
                rows.map(|(method, path)| ((*method).into(), (*path).into()))
                    .collect()
            };
            // The scans see the real tables.
            assert!(routes.len() > 60, "{routes:?}");
            assert!(routes.is_superset(&own(&[
                ("post", "/skills/run"),
                ("post", "/dci/deliberate"),
                ("get", "/kg/lookup"),
                ("get", "/"),
                ("post", "/v1/chat/completions"),
                ("websocket", "/portal/term/{port}"),
            ])));
            assert_eq!(
                auth_paths("_AUTH_GATED_PREFIXES", ")"),
                set(["/v1", "/a2a", "/dci", "/iostest", "/kg", "/skills"])
            );
            assert!(auth_paths("_AUTH_OPEN_PATHS", "})").contains("/v1/agents"));
            for path in PUBLIC {
                assert!(
                    routes.iter().any(|route| route.1 == path),
                    "{path} is no route any more"
                );
            }

            assert_eq!(unprobed(&routes, &probes), [""; 0]);
            // Too few probes, a new route and a probe of another method are all seen.
            let few =
                unprobed(&routes, &set(["/", "/v1/chat/completions", "/a2a"])).join("\n") + "\n";
            for path in ["/skills/run", "/dci/deliberate", "/kg/lookup", "/iostest"] {
                has(&few, &[&format!(" {path}\n")])?;
            }
            let http: BTreeSet<&str> = probes
                .iter()
                .copied()
                .filter(|p| !p.starts_with("ws:"))
                .collect();
            assert!(unprobed(&routes, &http).contains(&"websocket /v1/events/ws".to_owned()));
            let more = [("get", "/newcap/run"), ("websocket", "/newws")];
            let all = &routes | &own(&more);
            assert_eq!(
                unprobed(&all, &probes),
                ["get /newcap/run", "websocket /newws"]
            );
            let post = set(["post:/newcap/run"]);
            assert_eq!(unprobed(&own(&[("post", "/newcap/run")]), &post), [""; 0]);
            assert_eq!(unprobed(&own(&more[..1]), &post), ["get /newcap/run"]);
            assert_eq!(
                unprobed(&own(&[("post", "/newcap/run")]), &set([])),
                ["post /newcap/run"]
            );
            Ok(())
        },
    ),
    (
        "the agent share is reached only through a proxy to its own server",
        || {
            let route = setting(&["tailscale", "serve", "routes", "agent_share"]);
            let proto = route.get("proto");
            let proto = proto.unwrap_or(setting(&["tailscale", "serve", "defaults", "proto"]));
            assert_eq!(proto.as_str(), Some("https"));
            assert_eq!(route["upstream"].as_str(), Some("agent_share"));
            assert_eq!(route["enabled"].as_bool(), Some(false));
            let unit = text("usr/lib/systemd/system/mios-agent-share.service");
            let service = |key| unit_values(unit, "Service", key);
            assert_eq!(service("DynamicUser"), ["yes"]);
            assert!(service("User").is_empty());
            assert_eq!(
                service("LoadCredential"),
                ["share.json:%t/mios-agent-share-config/config.json"]
            );
            assert_eq!(
            service("ExecStart"),
            ["/usr/libexec/mios/mios-tailscale-sync --share-serve --share-config %d/share.json"]
        );
            assert_eq!(
                unit_values(unit, "Unit", "Requires"),
                ["mios-agent-share-config.service"]
            );
            // Folder and path come from the settings, the host's over the shipped ones.
            let folder = setting(&["paths", "srv_agent_share_dir"]).as_str().unwrap();
            let path = route["path"].as_str().unwrap();
            lacks(unit.split_once("\n[Service]").unwrap().1, &[folder, path])?;
            let dir = tempfile::tempdir()?;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))?;
            let host = dir.path().join("host.toml");
            write(
            &host,
            "[paths]\nsrv_agent_share_dir = \"/srv/elsewhere\"\n[tailscale.serve.routes.agent_share]\npath = \"/s/\"\n",
        );
            let out = dir.path().join("share.json");
            for (host, want) in [
                (Path::new("/nonexistent"), (folder, path)),
                (&host, ("/srv/elsewhere", "/s/")),
            ] {
                sync(host)
                    .args(["--share-project".as_ref(), out.as_os_str()])
                    .ok()?;
                let got: Value = serde_json::from_str(&std::fs::read_to_string(&out)?)?;
                assert_eq!(
                    (&got["root"], &got["prefix"]),
                    (&json!(want.0), &json!(want.1))
                );
            }
            // Agents write into the share, and into the Portal's inbox without being able to list it.
            let inbox = setting(&["paths", "run_credential_inbox_dir"])
                .as_str()
                .unwrap();
            let made = text("usr/lib/tmpfiles.d/50-mios.conf").lines();
            let made: Vec<Vec<&str>> = made.map(|line| line.split_whitespace().collect()).collect();
            for want in [
                ["d", folder, "2775", "1000", "mios-ai", "-"],
                ["d", inbox, "1730", "root", "mios-ai", "-"],
            ] {
                assert!(
                    made.iter().any(|line| line[..] == want),
                    "tmpfiles.d has no {want:?}"
                );
            }
            Ok(())
        },
    ),
];
