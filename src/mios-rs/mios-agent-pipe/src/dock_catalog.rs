// AI-hint: The apps and services of all machines that the person at this desktop may open, with an address only for those that answered just now.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/dock_catalog.py, src/mios-rs/mios-agent-pipe/src/dock_pins.rs, src/mios-rs/mios-agent-pipe/src/routing/portal_home.rs, usr/share/mios/mios.toml [tailscale.services] [remote.apps]
//! Names, routes and labels are those the Portal uses. This machine's own switches say what it offers, not what the
//! other machines do, so every name is asked over https.
use crate::{
    app::{App, Part},
    auth,
    dock_pins::{self, identity, is_app_id, row_of, Outcome},
    http, py,
    routing::portal_home::{entries, probes, read_home, rows, ssot_facts, str_of},
};
use axum::{extract::State, http::request::Parts, response::Response, routing::get};
use futures_util::future::join_all;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
    time::Instant,
};
use tokio::sync::Mutex;

pub const PATH: &str = "/portal/dock-catalog";
const READ: &str = concat!("SELECT uid, meta FROM account WHERE ", identity!());
const ICON: &str = "applications-internet";

/// The last catalog, with no person or credential in it. Held while a new one is made, so that one search serves all.
#[derive(Default)]
struct Found(Mutex<Option<(Instant, Arc<Vec<Value>>)>>);

impl Part for Found {
    fn build(_: &App) -> Self {
        Found::default()
    }
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

fn is_id(text: &str) -> bool {
    static ID: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[a-z0-9][a-z0-9-]{0,62}$"));
    ID.is_match(text)
}

/// The name of a service without a label: "open-webui" becomes "Open Webui", and "ai" becomes "AI".
fn title(service: &str) -> String {
    if service.len() <= 3 {
        return service.to_uppercase();
    }
    let mut after_letter = false;
    let shown = service
        .replace('-', " ")
        .chars()
        .map(|c| {
            let inside = std::mem::replace(&mut after_letter, c.is_ascii_alphabetic());
            if inside {
                c
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect();
    shown
}

/// The [tailscale.services] names with a web page, by name. A name that a [desktop.launchers] entry already opens keeps
/// that entry's id, so a pin stays valid.
fn named_rows(merged: &Value, ssot: &Value, tailnet: &Value) -> Vec<Value> {
    static SUFFIX: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^(?:[a-z0-9][a-z0-9-]{0,62}\.)+ts\.net$"));
    let suffix = str_of(&tailnet["suffix"]).to_lowercase();
    let suffix = suffix.trim_matches('.');
    if !SUFFIX.is_match(suffix) {
        return Vec::new();
    }
    let (routes, home, ports) = (&ssot["serve"]["routes"], &ssot["home"], &ssot["ports"]);
    let mut launchers: Vec<_> = entries(&merged["desktop"]["launchers"])
        .filter(|(id, launcher)| id.starts_with("mios-svc-") && launcher.is_object())
        .collect();
    launchers.sort_unstable_by_key(|(id, _)| *id);
    let mut services: Vec<_> = entries(&ssot["services"]["items"]).collect();
    services.sort_unstable_by_key(|(name, _)| *name);
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for (service, item) in services.into_iter().filter(|(name, _)| is_id(name)) {
        let mut offered = rows(&item["routes"]).iter().map(str_of);
        let Some(route_id) = offered.find(|id| routes[*id]["proto"] == "https") else {
            continue;
        };
        let route = &routes[route_id];
        let port_key = str_of(&route["upstream"]);
        let own = launchers.iter().find(|(_, launcher)| {
            let opens = &launcher["port_key"];
            opens == port_key || opens == route_id
        });
        let (id, launcher) = own.map_or_else(
            || (format!("mios-svc-{service}"), &Value::Null),
            |(id, launcher)| ((*id).clone(), *launcher),
        );
        if !is_app_id(&id) || !seen.insert(id.clone()) {
            continue;
        }
        let path = (route["front_door"] == true).then_some(str_of(&route["path"]));
        let app_paths = &home["app_paths"];
        let app_path = app_paths.get(port_key).or_else(|| app_paths.get(route_id));
        let path = format!(
            "{}/{}",
            path.unwrap_or("").trim_end_matches('/'),
            str_of(app_path.unwrap_or(&Value::Null)).trim_start_matches('/')
        );
        if !path.starts_with('/')
            || path.starts_with("//")
            || path.contains(['\\', '?', '#', '\r', '\n'])
        {
            continue;
        }
        let labels = &home["labels"];
        let label = [&launcher["title"], &labels[port_key], &labels[route_id]];
        let label = label.into_iter().find(|label| py::truthy(label));
        let icon = &launcher["icon"];
        let port = match &launcher["port_key"] {
            Value::String(key) if !key.is_empty() => key,
            _ if ports.get(route_id).is_some() => route_id,
            _ => port_key,
        };
        out.push(json!({
            "id": id, "kind": "service", "service": service, "name": label.map_or_else(|| title(service), py::str),
            "icon": if py::truthy(icon) { py::str(icon) } else { ICON.into() },
            "href": format!("https://{service}.{suffix}{path}"),
            "local_id": own.map_or("", |_| &id), "local_port": ports.get(port).unwrap_or(&json!(0)),
        }));
    }
    out
}

/// The [remote.apps] in their order: apps in a browser, beside the desktop sessions.
fn remote_apps(merged: &Value) -> Vec<Value> {
    let table = &merged["remote"]["apps"];
    let known = |id: &Value| {
        let id = id.as_str().filter(|id| is_id(id))?;
        let (label, transport) = (str_of(&table[id]["label"]), str_of(&table[id]["transport"]));
        (!label.is_empty() && !transport.is_empty()).then(|| {
            json!({"id": format!("mios-app-{id}"), "kind": "remote-app", "service": id, "name": label, "icon": ICON,
                   "href": "", "transport": transport, "local_id": "", "local_port": 0})
        })
    };
    rows(&table["order"]).iter().filter_map(known).collect()
}

/// `row` with the state of its page: "online" when it answered properly or asks for a login.
async fn asked(mut row: Value, timeout: f64) -> Value {
    let request = http::get(str_of(&row["href"])).timeout(timeout).direct();
    let ask = async {
        let reply = request.send().await?;
        let status = reply.status;
        reply.bytes().await.map(|_| status)
    };
    let online = matches!(ask.await, Ok(200..=399 | 401));
    row["state"] = if online { "online" } else { "offline" }.into();
    row
}

/// What there is on any machine, for whoever asks within [portal.home].cache_s.
async fn discover(app: &Arc<App>) -> Arc<Vec<Value>> {
    let (merged, home) = read_home(app).await;
    let mut apps = remote_apps(&merged);
    for app in &mut apps {
        app["state"] = "unknown".into();
    }
    let Some(home) = home else {
        return apps.into();
    };
    let cache = app.part::<Found>();
    let mut found = cache.0.lock().await;
    let limit = home["cache_s"].as_f64().unwrap_or_default();
    if let Some((_, rows)) = found
        .as_ref()
        .filter(|(at, _)| at.elapsed().as_secs_f64() < limit)
    {
        return rows.clone();
    }
    let timeout = home["probe_timeout_s"].as_f64().unwrap_or_default();
    let tailnet = probes::tailnet(timeout).await;
    let services = named_rows(&merged, &ssot_facts(app, &merged, &home), &tailnet);
    let mut all = join_all(services.into_iter().map(|row| asked(row, timeout))).await;
    all.extend(apps);
    let all = Arc::new(all);
    *found = Some((Instant::now(), all.clone()));
    all
}

/// What this person may open; a service that did not answer is listed without its address.
fn offered(person: &Value, found: &[Value]) -> Value {
    let may_open =
        |row: &&Value| row["kind"] != "service" || auth::may_use(person, str_of(&row["service"]));
    let services = found.iter().filter(may_open).cloned().map(|mut row| {
        if row["state"] != "online" {
            row["href"] = "".into();
        }
        row
    });
    json!({"services": services.collect::<Vec<_>>()})
}

/// The search may take seconds, so the login database is asked again after it.
async fn read(app: &Arc<App>, who: &(u32, String)) -> Outcome {
    if let refused @ (_, None) = row_of(app, READ, who).await? {
        return Ok(refused);
    }
    let found = discover(app).await;
    let (status, person) = row_of(app, READ, who).await?;
    Ok((status, person.map(|person| offered(&person, &found))))
}

async fn dock_catalog(State(app): State<Arc<App>>, request: Parts) -> Result<Response, Response> {
    let who = dock_pins::person(&app, &request).await?;
    Ok(dock_pins::answer(read(&app, &who).await))
}

pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new().route(PATH, get(dock_catalog))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        account_identity::tests::{page, shipped, PEER},
        routing::portal_home::home_config,
        shared_login::{
            fake::{self, Does},
            SharedLogin,
        },
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn names_come_from_the_settings_and_each_person_sees_their_own() {
        let route = |path: &str, front: bool, upstream: &str| json!({"proto": "https", "path": path, "front_door": front, "upstream": upstream});
        let ssot = json!({
            "serve": {"routes": {
                "a_web": route("/base/", true, "a_port"), "b_web": route("/base", false, "b_port"),
                "c_web": route("//evil.test", true, "c_port"), "d_web": route("/x?y", true, "d_port"),
                "k3s_web": route("", true, "k3s"), "ssh": {"proto": "tcp", "upstream": "ssh"},
            }},
            "services": {"items": {
                "k3s-web": {"routes": ["k3s_web"]}, "a": {"routes": ["ssh", "a_web"]}, "a-again": {"routes": ["a_web"]},
                "b": {"routes": ["b_web"]}, "c": {"routes": ["c_web"]}, "d": {"routes": ["d_web"]},
                "shell": {"routes": ["ssh"]}, "under_score": {"routes": ["b_web"]},
            }},
            "home": {"app_paths": {"b_web": "/ui/"}, "labels": {"b_port": "The B"}},
            "ports": {"a_port": 1, "b_port": 2, "k3s_web": 3},
        });
        let merged = json!({"desktop": {"launchers": {
            "mios-svc-zz": {"port_key": "a_port"},
            "mios-svc-a-old": {"port_key": "a_web", "title": "A!", "icon": "a-icon"},
            "other": {"port_key": "b_port"},
        }}});
        // From the Python with the same input.
        let wanted = json!([
            {"id": "mios-svc-a-old", "kind": "service", "service": "a", "name": "A!", "icon": "a-icon",
             "href": "https://a.t.ts.net/base/", "local_id": "mios-svc-a-old", "local_port": 0},
            {"id": "mios-svc-b", "kind": "service", "service": "b", "name": "The B", "icon": ICON,
             "href": "https://b.t.ts.net/ui/", "local_id": "", "local_port": 2},
            {"id": "mios-svc-k3s-web", "kind": "service", "service": "k3s-web", "name": "K3S Web", "icon": ICON,
             "href": "https://k3s-web.t.ts.net/", "local_id": "", "local_port": 3},
        ]);
        let got = named_rows(&merged, &ssot, &json!({"suffix": "T.ts.net."}));
        assert_eq!(Value::from(got), wanted);

        // What is shipped: one row for each id, with the addresses all machines share.
        let app = App::for_test(&shipped(), &[]);
        let shipped = app.test_toml().unwrap();
        let facts = ssot_facts(&app, shipped, &home_config(&app, shipped).unwrap());
        let all = named_rows(shipped, &facts, &json!({"suffix": "tail-test.ts.net"}));
        let ids: HashSet<_> = all.iter().map(|row| str_of(&row["id"])).collect();
        assert_eq!(ids.len(), all.len());
        let one = |service: &str| all.iter().find(|row| row["service"] == service);
        for (service, page) in [
            ("code-server", ""),
            ("guacamole", "guacamole/"),
            ("agent-share", "share/"),
        ] {
            let href = format!("https://{service}.tail-test.ts.net/{page}");
            assert_eq!(one(service).unwrap()["href"], href, "{service}");
        }
        for key in ["id", "local_id"] {
            assert_eq!(
                one("code-server").unwrap()[key],
                "mios-svc-code-server",
                "{key}"
            );
        }
        assert_eq!(one("rdp-gnome"), None);
        let apps = remote_apps(shipped);
        let order: Vec<_> = apps.iter().map(|app| app["service"].clone()).collect();
        assert_eq!(shipped["remote"]["apps"]["order"], Value::from(order));
        assert!(!apps.is_empty() && apps.iter().all(|app| app["kind"] == "remote-app"));
        for (merged, ssot) in [(&merged, &ssot), (shipped, &facts)] {
            for suffix in [Value::Null, "evil.example.com/@".into(), "ts.net".into()] {
                let tailnet = json!({ "suffix": suffix });
                assert_eq!(
                    named_rows(merged, ssot, &tailnet),
                    [Value::Null; 0],
                    "{tailnet}"
                );
            }
        }
        assert!(named_rows(&merged, &ssot, &Value::Null).is_empty());

        let service = |name: &str, state: &str| json!({"kind": "service", "service": name, "href": "https://x", "state": state});
        let found = [
            service("open-webui", "online"),
            service("forge", "online"),
            service("ai", "offline"),
            json!({"kind": "remote-app", "service": "ide", "href": "", "state": "unknown"}),
        ];
        let seen = |person: Value| -> Vec<String> {
            let seen = offered(&person, &found);
            let shown =
                |row: &Value| format!("{}{}", str_of(&row["service"]), str_of(&row["href"]));
            rows(&seen["services"]).iter().map(shown).collect()
        };
        for (uid, meta, want) in [
            (
                2000,
                json!({"services": ["open-webui", "ai"]}),
                &["open-webuihttps://x", "ai", "ide"][..],
            ),
            (2000, json!({"services": ["ai"]}), &["ai", "ide"]),
            (2000, Value::Null, &["ide"]),
            (
                1000,
                json!({}),
                &["open-webuihttps://x", "forgehttps://x", "ai", "ide"],
            ),
        ] {
            assert_eq!(
                seen(json!({"uid": uid, "meta": meta})),
                want,
                "{uid} {meta}"
            );
        }
    }

    #[tokio::test]
    async fn a_search_is_shared_and_ends_with_a_second_look_at_the_person() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut asked = [0; 999];
                let size = socket.read(&mut asked).await.unwrap();
                let asked = String::from_utf8_lossy(&asked[..size]).into_owned();
                let status = &asked["GET /".len()..][..3];
                let answer = format!("HTTP/1.1 {status} X\r\nlocation: /500\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        for (page, state) in [
            ("200", "online"),
            ("302", "online"),
            ("401", "online"),
            ("403", "offline"),
            ("404", "offline"),
            ("503", "offline"),
            ("502", "offline"),
        ] {
            let row = json!({"href": format!("http://{address}/{page}")});
            assert_eq!(asked(row, 3.0).await["state"], state, "{page}");
        }
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr();
        let row = json!({"href": format!("http://{}/", closed.unwrap())});
        assert_eq!(asked(row, 3.0).await["state"], "offline", "nobody listens");

        // One search for all who ask within cache_s, then a new one. No service is named, so no machine is asked.
        let mut toml: toml::Table = shipped().parse().unwrap();
        toml.remove("tailscale");
        let app = App::for_test(&toml.to_string(), &[]);
        let (first, second) = tokio::join!(discover(&app), discover(&app));
        assert!(Arc::ptr_eq(&first, &second), "asked at the same moment");
        let plant = |age: u64| {
            let row = json!({"kind": "service", "service": "old", "state": "online"});
            let at = Instant::now() - std::time::Duration::from_secs(age);
            let cache = app.part::<Found>();
            *cache.0.try_lock().unwrap() = Some((at, vec![row].into()));
        };
        plant(0);
        assert_eq!(discover(&app).await[0]["service"], "old", "within cache_s");
        plant(3600);
        assert_eq!(discover(&app).await, first, "after cache_s");

        let toml = "[remote.apps]\norder = ['ide', 'half', 1, 'order']\nide = {label = 'IDE', transport = 'code-server'}\nhalf = {label = 'x'}";
        let ide = r#"{"services":[{"id":"mios-app-ide","kind":"remote-app","service":"ide","name":"IDE","icon":"applications-internet","href":"","transport":"code-server","local_id":"","local_port":0,"state":"unknown"}]}"#;
        let unknown = r#"{"error":"the login database does not know this person"}"#;
        let outage = r#"{"error":"temporarily_unavailable"}"#;
        // The fake server looks its rows up several times for one question, so the first round counts how often.
        let mut known_for = usize::MAX;
        for (case, does, status, body, questions) in [
            ("known", Does::SayYes, 200, ide, 2),
            ("forgotten during the search", Does::SayYes, 403, unknown, 2),
            ("never known", Does::SayYes, 403, unknown, 1),
            ("outage", Does::HaveEnded, 503, outage, 0),
        ] {
            let looked = Arc::new(AtomicUsize::new(0));
            let count = looked.clone();
            let server = fake::server(&[does], move |_| {
                let known = count.fetch_add(1, Ordering::SeqCst) < known_for;
                let person = json!({"uid": PEER.0, "meta": null});
                known.then_some(person).into_iter().collect()
            })
            .await;
            let app = App::for_test(toml, &[]);
            assert!(app.preset(SharedLogin {
                servers: vec![server.url.clone()].into(),
            }));
            let got = page(&app, router(), PATH).await;
            assert_eq!(got, (status, body.to_owned()), "{case}");
            let asked = server.asked.lock().unwrap().clone();
            let asked = asked.iter().filter(|sql| sql.contains("FROM account"));
            assert_eq!(asked.count(), questions, "{case}");
            known_for = if case == "known" {
                looked.load(Ordering::SeqCst) / 2
            } else {
                0
            };
        }
    }
}
