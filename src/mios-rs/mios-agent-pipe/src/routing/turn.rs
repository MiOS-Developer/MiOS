// AI-hint: Per-turn helpers: which agents are reachable, which agent takes a role, removal of thinking tags, and the last user text.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/turn.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/server/settings.rs
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use futures_util::future::{join_all, BoxFuture};
use regex::Regex;
use serde_json::{json, Value};

use super::agentreg::{AgentRegistry, Registry};
use crate::{
    access::authn::probe_auth_headers,
    app::{App, Part},
    http,
    kernel::config::{env_set, Config},
    py,
    server::{enrich::should_health_probe, settings::Settings},
};

/// `_NODE_LIVE`: when each agent was last probed (`py::now`) and whether it answered.
/// The circuit breaker in agent_call writes here too.
#[derive(Default)]
pub struct NodeLive(Mutex<HashMap<String, (f64, bool)>>);

impl Part for NodeLive {
    fn build(_app: &App) -> Self {
        NodeLive::default()
    }
}

impl NodeLive {
    pub fn get(&self, name: &str) -> Option<(f64, bool)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .copied()
    }

    /// Record the agent as reachable or not, as of now.
    pub fn mark(&self, name: &str, reachable: bool) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), (py::now(), reachable));
    }
}

/// Names of the enabled agents that are reachable, probing those whose last result is too old.
pub fn live_agent_names<'a>(app: &'a Arc<App>) -> BoxFuture<'a, HashSet<String>> {
    Box::pin(async move {
        let agents = app.part::<AgentRegistry>().all();
        live_among(app, &agents).await
    })
}

async fn live_among(app: &Arc<App>, agents: &Registry) -> HashSet<String> {
    let settings = app.part::<Settings>();
    let (fresh_for, limit) = (
        settings.node_liveness_ttl_s,
        settings.node_liveness_connect_s,
    );
    let known = app.part::<NodeLive>();
    let now = py::now();
    let mut live = HashSet::new();
    let mut probes = Vec::new();
    for (name, cfg) in agents {
        let endpoint = cfg["endpoint"].as_str().unwrap_or_default();
        if cfg["enabled"] == json!(false) || endpoint.trim().is_empty() {
            continue;
        }
        let reachable = if should_health_probe(cfg) {
            known
                .get(name)
                .filter(|(at, _)| now - at < fresh_for)
                .map(|(_, reachable)| reachable)
        } else {
            Some(true)
        };
        match reachable {
            Some(true) => {
                live.insert(name.clone());
            }
            Some(false) => {}
            None => probes.push(async move { (name, answers(app, endpoint, limit).await) }),
        }
    }
    for (name, reachable) in join_all(probes).await {
        known.mark(name, reachable);
        if reachable {
            live.insert(name.clone());
        }
    }
    live
}

/// Whether the endpoint lists its models.
async fn answers(app: &Arc<App>, endpoint: &str, limit: f64) -> bool {
    let endpoint = endpoint.trim_end_matches('/');
    if endpoint.is_empty() {
        return false;
    }
    let reply = http::get(format!("{endpoint}/models"))
        .headers(probe_auth_headers(app, endpoint))
        .verify(app.part::<Config>().probe_verify_tls)
        .timeout(limit)
        .send()
        .await;
    match reply {
        Ok(reply) if reply.ok() => reply.bytes().await.is_ok(),
        _ => false,
    }
}

/// Name and configuration of the agent with this role, else the default, else the first. The endpoint is empty
/// when the agent is health-gated and not known to be reachable. An empty registry gives an unnamed agent
/// without an endpoint, which callers answer with the backend.
pub fn pick_agent(app: &Arc<App>, role: &str) -> (String, Value) {
    pick_among(app, &app.part::<AgentRegistry>().all(), role)
}

fn pick_among(app: &Arc<App>, agents: &Registry, role: &str) -> (String, Value) {
    let role = role.to_lowercase();
    let role = role.trim();
    let has_role = |cfg: &Value| cfg["role"].as_str().unwrap_or_default().to_lowercase() == role;
    let chosen = agents
        .iter()
        .find(|(_, cfg)| !role.is_empty() && has_role(cfg))
        .or_else(|| agents.iter().find(|(_, cfg)| py::truthy(&cfg["default"])))
        .or_else(|| agents.iter().next());
    let Some((name, cfg)) = chosen else {
        return (String::new(), json!({"endpoint": ""}));
    };
    let mut cfg = cfg.clone();
    let reachable = || matches!(app.part::<NodeLive>().get(name), Some((_, true)));
    if py::truthy(&cfg["health_gate"]) && !reachable() {
        cfg["endpoint"] = json!("");
        let model = env_set(app, "MIOS_AI_MODEL").unwrap_or_default();
        if !model.trim().is_empty() {
            cfg["model"] = json!(model.trim());
        }
    }
    (name.clone(), cfg)
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// The answer without the model's thinking.
pub fn strip_think_tags(text: &str) -> String {
    static OPENER: LazyLock<Regex> = LazyLock::new(|| {
        regex(r"(?i)<(think|thinking|thought|reasoning|reflection|scratchpad)\b[^>]*>")
    });
    static LEFTOVER: LazyLock<Regex> = LazyLock::new(|| {
        regex(r"(?i)</?(?:think|thinking|thought|reasoning|reflection|scratchpad)\b[^>]*>\s*")
    });
    static SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"[ \t]+"));
    static BLANK_LINES: LazyLock<Regex> = LazyLock::new(|| regex(r"\n\s*\n"));

    let lower = text.to_ascii_lowercase();
    let openers = ["<think", "<thought", "<reason", "<reflect", "<scratch"];
    if !openers.iter().any(|opener| lower.contains(opener)) {
        return text.to_owned();
    }
    // Cut each block that ends in its own closing tag. The byte positions in `lower` are those in `text`.
    let (mut answer, mut kept, mut from) = (String::new(), 0, 0);
    while let Some(found) = OPENER.captures_at(text, from) {
        let (Some(opener), Some(tag)) = (found.get(0), found.get(1)) else {
            break;
        };
        let closer = format!("</{}>", tag.as_str().to_ascii_lowercase());
        match lower[opener.end()..].find(&closer) {
            Some(at) => {
                answer.push_str(&text[kept..opener.start()]);
                kept = opener.end() + at + closer.len();
                from = kept;
            }
            None => from = opener.start() + 1,
        }
    }
    answer.push_str(&text[kept..]);
    // A block that is still open takes the rest of the text with it.
    if let Some(open) = OPENER.find(&answer) {
        answer.truncate(open.start());
    }
    let answer = LEFTOVER.replace_all(&answer, "");
    let answer = SPACES.replace_all(&answer, " ");
    BLANK_LINES.replace_all(&answer, "\n").trim().to_owned()
}

/// Text of the newest user message: its first text part when the content is a list, empty when there is none.
pub fn extract_last_user_text(messages: &[Value]) -> String {
    let newest = messages.iter().rev().find(|m| m["role"] == "user");
    let content = newest.map_or(&Value::Null, |message| &message["content"]);
    let text = match content {
        Value::Array(parts) => parts
            .iter()
            .find(|part| part["type"] == "text")
            .map_or(&Value::Null, |part| &part["text"]),
        other => other,
    };
    text.as_str().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agents(value: Value) -> Registry {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn a_role_picks_its_agent_and_an_unreachable_one_loses_its_endpoint() {
        let app = App::for_test("", &[("MIOS_AI_MODEL", " small ")]);
        let all = agents(json!({
            "alpha": {"role": "Coder", "endpoint": "http://a"},
            "beta": {"role": "research", "default": true, "endpoint": "http://b"},
            "worker": {"role": "heavy", "endpoint": "http://w", "model": "big", "health_gate": true},
        }));
        assert_eq!(pick_among(&app, &all, " coder ").0, "alpha");
        assert_eq!(pick_among(&app, &all, "nobody").0, "beta");
        assert_eq!(pick_among(&app, &agents(json!({"only": {}})), "").0, "only");
        let picked = pick_among(&app, &all, "heavy").1;
        assert_eq!(
            (&picked["endpoint"], &picked["model"]),
            (&json!(""), &json!("small"))
        );
        app.part::<NodeLive>().mark("worker", true);
        assert_eq!(pick_among(&app, &all, "heavy").1, all["worker"]);
        assert_eq!(pick_among(&app, &Registry::new(), "").0, "");
    }

    #[test]
    fn thinking_is_removed_as_the_python_did() {
        for (text, answer) in [
            ("Before. <think>internal</think> After.", "Before. After."),
            ("H.\n<think>m\nt</think>\nF.", "H.\nF."),
            ("Body. <think>unclosed", "Body."),
            ("<THINK>x</Think> kept", "kept"),
            ("a </think> b  c", "a </think> b  c"),
            ("<think>a<thinking>b</thinking>c</think>d  e", "d e"),
            ("<thinking>x</think>y</thinking>z", "z"),
            ("<thought>1 <reasoning>2</reasoning> 3", ""),
            ("<think\n\nx=1>é</think>\n \n\nÉ", "É"),
            ("<thinker>no</thinker>  a", "<thinker>no</thinker> a"),
            ("p<think <reflection>q</reflection>r", "p<think r"),
        ] {
            assert_eq!(strip_think_tags(text), answer, "{text}");
        }
    }

    #[test]
    fn the_newest_user_text_is_found_in_text_and_in_parts() {
        let text = |messages: Value| extract_last_user_text(messages.as_array().unwrap());
        assert_eq!(
            text(
                json!([{"role": "user", "content": "1"}, {"role": "user", "content": "2"},
                {"role": "assistant", "content": "3"}, "x"])
            ),
            "2"
        );
        assert_eq!(
            text(json!([{"role": "user", "content": [
                {"type": "image_url"}, {"type": "text", "text": "describe"}, {"type": "text", "text": "no"}]}])),
            "describe"
        );
        assert_eq!(text(json!([{"role": "assistant", "content": "hi"}])), "");
    }

    #[tokio::test]
    async fn a_recent_probe_is_trusted_and_a_switched_off_agent_is_never_live() {
        let app = App::for_test("", &[]);
        let gated = |endpoint: &str| json!({"endpoint": endpoint, "health_gate": true});
        let all = agents(json!({
            "up": gated("http://127.0.0.1:1"), "down": gated("http://127.0.0.1:1"),
            "off": {"endpoint": "http://127.0.0.1:1", "enabled": false, "health_gate": true},
            "blank": gated("  "), "none": {}, "number": {"endpoint": 1},
        }));
        app.part::<NodeLive>().mark("up", true);
        app.part::<NodeLive>().mark("down", false);
        app.part::<NodeLive>().mark("off", true);
        assert_eq!(
            live_among(&app, &all).await,
            HashSet::from(["up".to_owned()])
        );
    }

    #[tokio::test]
    #[ignore = "needs access::authn::probe_auth_headers"]
    async fn only_an_endpoint_that_lists_its_models_is_live() {
        use axum::{http::StatusCode, response::Redirect, routing::get, Router};
        let router = Router::new()
            .route("/up/models", get(|| async { "{}" }))
            .route("/locked/models", get(|| async { StatusCode::UNAUTHORIZED }))
            .route(
                "/moved/models",
                get(|| async { Redirect::temporary("/up/models") }),
            )
            .route("/slow/models", get(std::future::pending::<&'static str>));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let app = App::for_test("", &[("MIOS_NODE_LIVENESS_CONNECT_S", "0.3")]);
        let mut all = Registry::new();
        for name in ["up", "locked", "moved", "slow"] {
            let endpoint = format!("{at}/{name}/");
            all.insert(
                name.into(),
                json!({"endpoint": endpoint, "health_gate": true}),
            );
        }
        all.insert(
            "refused".into(),
            json!({"endpoint": "http://127.0.0.1:1", "health_gate": true}),
        );
        assert_eq!(
            live_among(&app, &all).await,
            HashSet::from(["up".to_owned()])
        );
        let known = app.part::<NodeLive>();
        for name in ["locked", "moved", "slow", "refused"] {
            assert!(!known.get(name).unwrap().1, "{name}");
        }
    }
}
