// AI-hint: Selects the shared native inference pool only from its signed lease, carried on cluster health and checked by the native verifier; never from HTTP metadata alone.
// AI-related: usr/lib/mios/agent-pipe/mios_native_sharing.py, tools/native/mios-gen/src/native_sharing.rs, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs
use crate::{
    app::{App, Part},
    http,
    kernel::config as settings,
    py,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    fs::Metadata,
    io::{Read, Write},
    net::{IpAddr, SocketAddr},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

pub const MAX_CARRIER_BYTES: usize = 65536;

/// A configured shared native pool has no currently verified serving lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativePoolUnavailable;

impl std::fmt::Display for NativePoolUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the shared native inference pool has no verified current lease")
    }
}
impl std::error::Error for NativePoolUnavailable {}

/// `[llamacpp.sharing]`, {} when it is absent.
pub fn config(app: &Arc<App>) -> Value {
    settings::toml_section(app, "llamacpp.sharing")
}

pub fn enabled(app: &Arc<App>) -> bool {
    config(app)["enabled"] == true
}

pub fn primary_enabled(app: &Arc<App>) -> bool {
    enabled(app) && config(app)["route_primary"] == true
}

fn text(why: impl std::fmt::Display) -> String {
    why.to_string()
}

/// The bytes of a small file that only root can have written, at a canonical absolute path. Blocking.
pub fn protected(path: &Path) -> Result<Vec<u8>, String> {
    if !path.is_absolute() || path.canonicalize().map_err(text)? != path {
        return Err("native sharing metadata must use a canonical absolute path".into());
    }
    let only_root_writes = |info: &Metadata| info.uid() == 0 && info.mode() & 0o022 == 0;
    let info = path.metadata().map_err(text)?;
    if !info.is_file() || !only_root_writes(&info) || info.len() > MAX_CARRIER_BYTES as u64 {
        return Err("native sharing metadata is not a bounded protected file".into());
    }
    for parent in path.ancestors().skip(1) {
        if !only_root_writes(&parent.metadata().map_err(text)?) {
            return Err("native sharing metadata has an unprotected parent".into());
        }
    }
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_CARRIER_BYTES as u64 + 1)
                .read_to_end(&mut data)
        })
        .map_err(text)?;
    if data.len() > MAX_CARRIER_BYTES {
        return Err("native sharing metadata is oversized".into());
    }
    Ok(data)
}

/// Exactly `payload` and `signature`, both text.
fn is_carrier(value: &Value) -> bool {
    value.as_object().is_some_and(|fields| fields.len() == 2)
        && value["payload"].is_string()
        && value["signature"].is_string()
}

/// This machine's own signed lease (`payload` and `signature` only) when it produces one. Blocking.
pub fn local_carrier(app: &Arc<App>) -> Option<Value> {
    let cfg = config(app);
    if cfg["producer"] != true {
        return None;
    }
    let file = py::str(cfg.get("receipt_file")?);
    read_carrier(&protected(Path::new(&file)).ok()?)
}

fn read_carrier(bytes: &[u8]) -> Option<Value> {
    let value = serde_json::from_slice(bytes).ok()?;
    (is_carrier(&value) && py::dumps(&value).len() <= MAX_CARRIER_BYTES).then_some(value)
}

/// What the native verifier vouched for.
struct Route {
    endpoint: String,
    model: String,
    expires_unix_s: f64,
    primary_qualified: bool,
}

#[derive(Default)]
struct Held {
    route: Option<(Route, Instant)>,
    /// Of the newest lease accepted, so that an older one is never taken after it.
    captured: i64,
    nonce: String,
}

struct Pool {
    verifier: PathBuf,
    /// Held during a check, so that concurrent turns share one.
    held: tokio::sync::Mutex<Held>,
}

impl Part for Pool {
    fn build(_: &App) -> Self {
        Pool {
            verifier: "/usr/bin/mios-gen".into(),
            held: Default::default(),
        }
    }
}

/// Endpoint and model of the pinned pool, None when sharing is off. An invalid lease is an error.
pub fn selected<'a>(
    app: &'a Arc<App>,
) -> BoxFuture<'a, Result<Option<(String, String)>, NativePoolUnavailable>> {
    Box::pin(async move {
        if !enabled(app) {
            return Ok(None);
        }
        let primary = primary_enabled(app);
        let pool = app.part::<Pool>();
        let mut held = pool.held.lock().await;
        if let Some((route, checked)) = &held.route {
            if checked.elapsed() < Duration::from_secs(5)
                && route.expires_unix_s > py::now() + 1.0
                && (!primary || route.primary_qualified)
            {
                return Ok(Some((route.endpoint.clone(), route.model.clone())));
            }
        }
        held.route = None;
        let checked = async {
            let envelope = current_envelope(app).await?;
            admit(&pool.verifier, &mut held, &envelope, primary).await
        };
        checked.await.map(Some).map_err(|why| {
            crate::warning!("{NativePoolUnavailable}: {why}");
            NativePoolUnavailable
        })
    })
}

async fn current_envelope(app: &Arc<App>) -> Result<Value, String> {
    let cfg = config(app);
    let envelope = if cfg["producer"] == true {
        let app = app.clone();
        tokio::task::spawn_blocking(move || local_carrier(&app))
            .await
            .map_err(text)?
    } else {
        // The place of the carrier is provisioned here, never taken from an unsigned reply.
        let url = py::str_or_empty(&cfg["health_url"]);
        if !is_tailnet_health(&url) {
            return Err(
                "native carrier must be the provisioned tailnet cluster health path".into(),
            );
        }
        fetch_carrier(&url).await?
    };
    envelope.ok_or_else(|| "no current native lease".into())
}

/// `http://ADDRESS[:PORT]/v1/cluster/health`, the address being a literal one of the tailnet.
fn is_tailnet_health(url: &str) -> bool {
    let address = url
        .get(..7)
        .filter(|scheme| scheme.eq_ignore_ascii_case("http://"))
        .and_then(|_| url[7..].strip_suffix("/v1/cluster/health"))
        .and_then(|host| {
            host.parse::<SocketAddr>()
                .or_else(|_| format!("{host}:80").parse())
                .ok()
        });
    address.is_some_and(|at| of_tailnet(at.ip()))
}

/// 100.64.0.0/10 and fd7a:115c:a1e0::/48.
pub(crate) fn of_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64,
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

async fn fetch_carrier(url: &str) -> Result<Option<Value>, String> {
    let response = http::get(url).timeout(5.0).send().await.map_err(text)?;
    if !response.ok() {
        return Err(format!("cluster health replied {}", response.status));
    }
    let raw = response.bytes_limited(262_144).await.map_err(text)?;
    let mut health: Value = serde_json::from_slice(&raw).map_err(text)?;
    Ok(health
        .get_mut("native_distributed")
        .map(Value::take)
        .filter(Value::is_object))
}

/// Have the lease verified and keep its route, unless it is older than the last one or expired.
async fn admit(
    verifier: &Path,
    held: &mut Held,
    envelope: &Value,
    primary: bool,
) -> Result<(String, String), String> {
    let verified = verify(verifier, envelope).await?;
    let (Some(endpoint), Some(model), true) = (
        verified["endpoint"].as_str(),
        verified["model"].as_str(),
        verified["state"] == "verified",
    ) else {
        return Err("native verifier did not admit a route".into());
    };
    let primary_qualified = verified["primary_qualified"] == true;
    if primary && !primary_qualified {
        return Err(
            "the shared model has no verified primary tool/context/concurrency qualification"
                .into(),
        );
    }
    let payload: Value =
        serde_json::from_str(envelope["payload"].as_str().unwrap_or("")).map_err(text)?;
    let (Some(captured), Some(nonce), Some(expires_unix_s)) = (
        py::int(&payload["captured_unix_s"]),
        verified["nonce"].as_str(),
        verified["expires_unix_s"].as_f64(),
    ) else {
        return Err("the native lease lacks its times or nonce".into());
    };
    if captured < held.captured
        || captured == held.captured && !held.nonce.is_empty() && nonce != held.nonce
    {
        return Err("native lease moved backwards".into());
    }
    if expires_unix_s <= py::now() + 1.0 {
        return Err("native lease expired during verification".into());
    }
    let chosen = (endpoint.to_owned(), model.to_owned());
    *held = Held {
        route: Some((
            Route {
                endpoint: chosen.0.clone(),
                model: chosen.1.clone(),
                expires_unix_s,
                primary_qualified,
            },
            Instant::now(),
        )),
        captured,
        nonce: nonce.to_owned(),
    };
    Ok(chosen)
}

/// The verifier reads the pinned key and the process, model and plan bindings itself; a reply from
/// the network chooses no program and no path.
async fn verify(verifier: &Path, envelope: &Value) -> Result<Value, String> {
    if !is_carrier(envelope) {
        return Err("invalid native lease carrier".into());
    }
    let raw = py::json(envelope).compact(false, true);
    if raw.len() > MAX_CARRIER_BYTES {
        return Err("oversized native lease carrier".into());
    }
    let mut source = tempfile::Builder::new()
        .prefix("mios-native-lease-")
        .suffix(".json")
        .tempfile()
        .map_err(text)?;
    source.write_all(raw.as_bytes()).map_err(text)?;
    let run = tokio::process::Command::new(verifier)
        .args(["distributed-inference", "verify-shared", "--envelope"])
        .arg(source.path())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let done = tokio::time::timeout(Duration::from_secs(8), run)
        .await
        .map_err(|_| "the native verifier timed out")?
        .map_err(text)?;
    if !done.status.success() {
        return Err(format!("the native verifier refused: {}", done.status));
    }
    serde_json::from_slice(&done.stdout).map_err(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ON: &str = "[llamacpp.sharing]\nenabled = true\n";

    fn envelope(captured: i64) -> Value {
        json!({"payload": json!({"captured_unix_s": captured}).to_string(), "signature": "signed"})
    }

    fn verdict(nonce: &str, more: Value) -> Value {
        let mut all = json!({"state": "verified", "endpoint": "http://100.64.0.1:8500/v1",
            "model": "pool", "expires_unix_s": py::now() + 120.0, "nonce": nonce});
        for (key, value) in more.as_object().unwrap() {
            all[key] = value.clone();
        }
        all
    }

    /// A verifier that keeps its arguments and envelope in `dir` and answers with `script`.
    fn verifier(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("verifier");
        // Written by another process: a write handle here could leak into a parallel test's child.
        let made = std::process::Command::new("sh")
            .args([
                "-c",
                "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                "sh",
            ])
            .arg(&path)
            .arg(format!(
                "#!/bin/sh\necho \"$1 $2 $3\" >> {0}/args\ncat \"$4\" > {0}/envelope\n{script}\n",
                dir.display()
            ))
            .status()
            .unwrap();
        assert!(made.success());
        path
    }

    fn says(dir: &Path, value: &Value) -> PathBuf {
        verifier(dir, &format!("echo '{value}'"))
    }

    #[test]
    fn a_carrier_is_exact_and_comes_from_a_protected_place() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let file = dir.join("lease");
        std::fs::write(&file, "{}").unwrap();
        std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o666))
            .unwrap();
        std::os::unix::fs::symlink("/etc/passwd", dir.join("link")).unwrap();
        assert_eq!(
            protected(Path::new("/etc/passwd")).unwrap(),
            std::fs::read("/etc/passwd").unwrap()
        );
        for (path, why) in [
            ("/etc/../etc/passwd".into(), "canonical"),
            ("etc/passwd".into(), "canonical"),
            (dir.join("link"), "canonical"),
            ("/etc".into(), "bounded protected file"),
            (file, "protected"),
            (dir.join("missing"), ""),
        ] {
            let refused = protected(&path).unwrap_err();
            assert!(refused.contains(why), "{path:?}: {refused}");
        }

        let lease = envelope(1);
        assert_eq!(
            read_carrier(lease.to_string().as_bytes()),
            Some(lease.clone())
        );
        for bad in [
            json!({"payload": "p"}),
            json!({"payload": "p", "signature": 1}),
            json!({"payload": "p", "signature": "s", "endpoint": "e"}),
            json!({"payload": "p", "other": "s"}),
            json!(["payload", "signature"]),
            json!({"payload": "\u{e9}".repeat(11_000), "signature": "s"}),
        ] {
            assert_eq!(read_carrier(bad.to_string().as_bytes()), None, "{bad}");
        }
        let app = App::for_test("[llamacpp.sharing]\nreceipt_file = '/etc/passwd'", &[]);
        assert_eq!(local_carrier(&app), None);

        for (url, taken) in [
            ("http://100.64.0.1:8700/v1/cluster/health", true),
            ("http://100.127.255.254/v1/cluster/health", true),
            ("http://[fd7a:115c:a1e0::1]:8700/v1/cluster/health", true),
            ("http://[fd7a:115c:a1e0::1]/v1/cluster/health", true),
            ("", false),
            ("http://example.invalid/v1/cluster/health", false),
            ("http://100.64.0.1:8700/v1/mcp/mesh", false),
            ("http://user@100.64.0.1:8700/v1/cluster/health", false),
            ("http://100.64.0.1@192.0.2.1/v1/cluster/health", false),
            ("https://100.64.0.1:8700/v1/cluster/health", false),
            ("http://100.64.0.1:8700/v1/cluster/health?x=1", false),
            ("http://100.64.0.1:8700/x/v1/cluster/health", false),
            ("http://100.64.1/v1/cluster/health", false),
            ("http://100.128.0.1/v1/cluster/health", false),
            ("http://127.0.0.1/v1/cluster/health", false),
            ("http://[fd7a:115c:a1e1::1]/v1/cluster/health", false),
            ("http://[::ffff:100.64.0.1]/v1/cluster/health", false),
        ] {
            assert_eq!(is_tailnet_health(url), taken, "{url}");
        }
    }

    async fn health_is_read_without_redirects_and_with_a_limit() {
        use axum::{response::Redirect, routing::get, Router};
        let app = Router::new()
            .route(
                "/good",
                get(|| async {
                    json!({"native_distributed": {"payload": "p", "signature": "s"}}).to_string()
                }),
            )
            .route("/none", get(|| async { r#"{"native_distributed": null}"# }))
            .route("/moved", get(|| async { Redirect::temporary("/good") }))
            .route("/big", get(|| async { "x".repeat(262_145) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        for (path, expected) in [
            ("good", Ok(Some(json!({"payload": "p", "signature": "s"})))),
            ("none", Ok(None)),
            ("moved", Err("307")),
            ("big", Err("262144")),
        ] {
            match (fetch_carrier(&format!("{at}/{path}")).await, expected) {
                (Err(why), Err(part)) => assert!(why.contains(part), "{path}: {why}"),
                (got, expected) => assert_eq!(got, expected.map_err(str::to_owned), "{path}"),
            }
        }
    }

    #[tokio::test]
    async fn only_a_current_verified_lease_selects_the_pool() {
        health_is_read_without_redirects_and_with_a_limit().await;

        // Whether it is on, and whether for the main model too; without a carrier nothing is selected.
        let off = "[llamacpp.sharing]\nroute_primary = true".to_owned();
        let primary = format!("{ON}route_primary = true\n");
        let elsewhere = "health_url = 'http://example.invalid/v1/cluster/health'";
        for (toml, is, got) in [
            (String::new(), (false, false), Ok(None)),
            (off, (false, false), Ok(None)),
            (ON.to_owned(), (true, false), Err(NativePoolUnavailable)),
            (
                format!("{ON}{elsewhere}"),
                (true, false),
                Err(NativePoolUnavailable),
            ),
            (primary.clone(), (true, true), Err(NativePoolUnavailable)),
        ] {
            let app = App::for_test(&toml, &[]);
            assert_eq!((enabled(&app), primary_enabled(&app)), is, "{toml}");
            assert_eq!(selected(&app).await, got, "{toml}");
            assert!(app.part::<Pool>().held.lock().await.route.is_none());
            // The place is refused before anything is asked.
            let refused = current_envelope(&app).await.unwrap_err();
            assert!(refused.contains("provisioned tailnet"), "{toml}: {refused}");
        }

        // A verified lease is kept for a while and never goes backwards.
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
        let app = App::for_test(ON, &[]);
        let program = says(dir.path(), &verdict("n1", json!({})));
        assert!(app.preset(Pool {
            verifier: program.clone(),
            held: Default::default(),
        }));
        let pool = app.part::<Pool>();
        let route = ("http://100.64.0.1:8500/v1".to_owned(), "pool".to_owned());
        let mut held = pool.held.lock().await;
        let first = admit(&program, &mut held, &envelope(100), false).await;
        assert_eq!(first, Ok(route.clone()));
        drop(held);
        assert_eq!(
            read("envelope"),
            r#"{"payload":"{\"captured_unix_s\":100}","signature":"signed"}"#
        );
        // From the cache: health_url is unset, so a new check could only fail.
        for _ in 0..2 {
            assert_eq!(selected(&app).await, Ok(Some(route.clone())));
        }
        assert_eq!(
            read("args"),
            "distributed-inference verify-shared --envelope\n",
            "asked once"
        );
        let other = says(dir.path(), &verdict("n2", json!({})));
        let mut held = pool.held.lock().await;
        for (label, captured, expected) in [
            ("older", 99, None),
            ("another of the same time", 100, None),
            ("newer", 101, Some(route)),
        ] {
            let got = admit(&other, &mut held, &envelope(captured), false).await;
            match expected {
                Some(route) => assert_eq!(got, Ok(route), "{label}"),
                None => assert!(got.unwrap_err().contains("backwards"), "{label}"),
            }
        }
        if let Some((route, _)) = &mut held.route {
            route.expires_unix_s = py::now() - 1.0;
        }
        drop(held);
        assert_eq!(selected(&app).await, Err(NativePoolUnavailable));
        assert!(pool.held.lock().await.route.is_none());

        // What the verifier does not vouch for is refused; the main model needs its own qualification.
        let qualified = |yes: bool| json!({"primary_qualified": yes});
        for (answer, main, why) in [
            (json!({"state": "stale"}), false, "did not admit"),
            (json!({"model": null}), false, "did not admit"),
            (json!({"nonce": null}), false, "lacks"),
            (json!({"expires_unix_s": py::now()}), false, "expired"),
            (qualified(false), true, "qualification"),
            (qualified(true), true, ""),
            (qualified(false), false, ""),
        ] {
            let program = says(dir.path(), &verdict("n", answer.clone()));
            let mut held = Held::default();
            let got = admit(&program, &mut held, &envelope(1), main).await;
            assert_eq!(got.is_ok(), why.is_empty(), "{answer}: {got:?}");
            assert_eq!(held.route.is_some(), why.is_empty(), "{answer}");
            assert!(got.err().unwrap_or_default().contains(why), "{answer}");
            if !main && why.is_empty() {
                // A route admitted for named use is not reused for the main model.
                let app = App::for_test(&primary, &[]);
                assert!(app.preset(Pool {
                    verifier: program,
                    held: tokio::sync::Mutex::new(held),
                }));
                assert_eq!(selected(&app).await, Err(NativePoolUnavailable));
            }
        }

        let refuses = verifier(dir.path(), "echo '{}'; exit 1");
        let mut held = Held::default();
        let forged = admit(&refuses, &mut held, &envelope(1), false).await;
        assert!(forged.unwrap_err().contains("refused") && held.route.is_none());
        std::fs::remove_file(dir.path().join("args")).unwrap();
        let huge = json!({"payload": "x".repeat(MAX_CARRIER_BYTES), "signature": "s"});
        for (carrier, why) in [(json!({"payload": "{}"}), "invalid"), (huge, "oversized")] {
            let refused = verify(&refuses, &carrier).await.unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
        let reached = dir.path().join("args").exists();
        assert!(!reached, "a bad carrier never reaches the verifier");
        let absent = dir.path().join("absent");
        assert!(verify(&absent, &envelope(1)).await.is_err());

        // An idle lane's configured places are not reported as calls in flight.
        use tower::ServiceExt;
        let limits = "[dispatch]\nlane_concurrency = 5\nlane_concurrency_cpu_node = 3";
        let app = App::for_test(limits, &[]);
        crate::vram_scheduler::lane_sem(&app, "cpu-node");
        let request = axum::http::Request::get("/v1/scheduler");
        let request = request.body(axum::body::Body::empty()).unwrap();
        let router = crate::kernel::clusterhealth::router().with_state(app);
        let reply = router.oneshot(request).await.unwrap().into_body();
        let shown = axum::body::to_bytes(reply, 1 << 20).await.unwrap();
        let shown: Value = serde_json::from_slice(&shown).unwrap();
        let lane =
            json!({"lane": "cpu-node", "cap": 3, "in_flight": 0, "available": 3, "queued": 0});
        assert!(
            shown["lanes"].as_array().unwrap().contains(&lane),
            "{shown}"
        );
    }
}
