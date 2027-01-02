// AI-hint: The swarm's planner: asks a model to split a request into independent tasks for the agents that are up.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/swarm.py, usr/lib/mios/agent-pipe/server.py, src/mios-rs/mios-agent-pipe/src/routing/swarm.rs
use super::{either, rows, text};
use crate::{
    app::App,
    context::grounding::env_grounding,
    http,
    kernel::{config::Config, httpclient},
    py,
    routing::{
        agentreg::{render_agent_catalog, AgentRegistry, Registry},
        jsonsalvage::loads_lenient,
        lanes_resolver::{inference_headers, pick_inference_backend},
        turn::live_agent_names,
    },
    server::{
        enrich::{depth_exhausted, dispatch_depth, traced_stage},
        registries::AgentCatalog,
        settings::Settings,
    },
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{Arc, LazyLock};

/// `_SWARM_SYSTEM`: the planner's prompt with the agents known at start, listed in the prompt registry as `swarm`.
pub fn swarm_system(app: &Arc<App>) -> String {
    app.part::<Settings>().swarm_system_head.to_owned() + &app.part::<AgentCatalog>().rendered
}

/// The tasks (`target_agent`, `refined_text`, `title`) a request splits into, traced as the "plan" stage; empty when
/// planning is off, the model fails or the dispatch depth is used up. Without earlier messages `history` is empty. Err when
/// the prompt cannot be built or the shared inference pool is unavailable.
pub fn plan_swarm<'a>(
    app: &'a Arc<App>,
    user_text: &'a str,
    history: &'a [Value],
) -> BoxFuture<'a, Result<Vec<Value>, String>> {
    traced_stage(app, "plan", Box::pin(plan(app, user_text, history)))
}

async fn plan(app: &Arc<App>, user_text: &str, history: &[Value]) -> Result<Vec<Value>, String> {
    let config = app.part::<Config>();
    if !config.planner_enabled || user_text.trim().is_empty() {
        return Ok(Vec::new());
    }
    if depth_exhausted(app) {
        crate::info!(
            "plan_swarm: dispatch depth {} is the limit -> no decomposition (degrade-closed)",
            dispatch_depth()
        );
        return Ok(Vec::new());
    }
    let live = live_agent_names(app).await;
    let all = app.part::<AgentRegistry>().all();
    let up: Registry = all
        .iter()
        .filter(|(name, _)| live.contains(*name))
        .map(|(name, row)| (name.clone(), row.clone()))
        .collect();
    let (roster, n) = if up.is_empty() {
        (app.part::<AgentCatalog>().rendered.clone(), all.len())
    } else {
        (render_agent_catalog(app, &up), up.len())
    };
    let settings = app.part::<Settings>();
    let head = format!(
        "{}\n{}{roster}",
        env_grounding(app).await?,
        settings.swarm_system_head
    );
    let messages = planner_messages(&head, n, user_text, history);
    let (endpoint, model) = pick_inference_backend(
        app,
        &config.planner_endpoint,
        &settings.swarm_model,
        &["MIOS_AGENT_PIPE_PLANNER_ENDPOINT"],
        &["MIOS_AGENT_PIPE_SWARM_MODEL"],
        false,
    )
    .await?;
    let payload = json!({
        "model": model, "messages": messages, "stream": false, "temperature": 0.0,
        "max_tokens": config.planner_max_tokens,
        "chat_template_kwargs": {"enable_thinking": false},
    });
    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    let request = http::post(url, &payload)
        .headers(inference_headers(app, &endpoint))
        .timeout(config.planner_timeout_s as f64);
    let Ok(response) = httpclient::post(app, request).await else {
        return Ok(Vec::new());
    };
    if response.status != 200 {
        return Ok(Vec::new());
    }
    let Ok(body) = response.bytes().await else {
        return Ok(Vec::new());
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(why) => {
            crate::warning!("swarm planner error: {why}");
            return Ok(Vec::new());
        }
    };
    let answer = json_part(&either(
        &body["choices"][0]["message"],
        "content",
        "reasoning_content",
    ));
    Ok(loads_lenient(&answer)
        .map(|parsed| planned_tasks(&parsed))
        .unwrap_or_default())
}

fn planner_messages(head: &str, n: usize, user_text: &str, history: &[Value]) -> Vec<Value> {
    let system = format!(
        "{head}\n\n{n} agents are available and the dispatcher SPREADS your facets \
         across ALL of them (reusing your facets when you give fewer than {n}). So emit the REAL distinct facets \
         of the request -- do NOT pad up to {n} with unrelated filler."
    );
    let mut messages = vec![json!({"role": "system", "content": system})];
    for earlier in &history[history.len().saturating_sub(4)..] {
        let limit = match earlier["role"].as_str() {
            Some("user") => 500,
            Some("assistant") => 220,
            _ => continue,
        };
        let content = earlier.get("content").map(py::str).unwrap_or_default();
        let content = content.trim();
        if !content.is_empty() {
            messages.push(json!({"role": earlier["role"], "content": py::head(content, limit)}));
        }
    }
    let asked = format!("{} /no_think", py::head(user_text, 4000));
    messages.push(json!({"role": "user", "content": asked}));
    messages
}

/// A model's answer without its thinking and the code fence around it.
fn json_part(answer: &str) -> String {
    static WRAPPING: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
            r"(?is)<think>.*?</think>\s*",
            r"^\s*```(?:json)?\s*\n?",
            r"\n?```\s*$",
        ]
        .map(|pattern| Regex::new(pattern).unwrap_or_else(|e| unreachable!("fixed pattern: {e}")))
    });
    WRAPPING.iter().fold(answer.to_owned(), |text, pattern| {
        pattern.replace_all(&text, "").into_owned()
    })
}

fn planned_tasks(parsed: &Value) -> Vec<Value> {
    rows(parsed, "subtasks")
        .iter()
        .filter_map(|given| {
            let task = text(given, "task");
            let query = text(given, "query");
            let title = if query.is_empty() { &task } else { &query };
            (!task.is_empty()).then(|| {
                json!({
                    "target_agent": text(given, "agent"), "refined_text": task,
                    "title": py::head(title, 72),
                })
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ctx, server::enrich::enter_dispatch_hop};
    use std::sync::Mutex;

    #[tokio::test]
    async fn a_request_is_split_only_when_it_may_be() {
        const PORTS: &str =
            "agent_pipe = 8640\nllm_light = 8500\nllm_heavy = 1\nhermes = 1\npgvector = 1\n\
                             open_webui = 1\nsearxng = 1\nopencode_gateway = 1\nprefilter = 1\n";
        let split = json!({"subtasks": [
            {"agent": "a", "task": "research the economy angle", "query": "economy news"},
            {"agent": "b", "task": "research the technology angle", "query": "tech news"},
        ]});
        let good = json!({"choices": [{"message": {"content": split.to_string()}}]}).to_string();
        let tasks = json!([
            {"target_agent": "a", "refined_text": "research the economy angle", "title": "economy news"},
            {"target_agent": "b", "refined_text": "research the technology angle", "title": "tech news"},
        ]);
        let none = json!([]);
        for (label, enabled, ports, ask, hops, reply, asked, expected) in [
            (
                "split",
                "true",
                PORTS,
                "what is happening in the world",
                0,
                (200, good.as_str()),
                1,
                Ok(&tasks),
            ),
            (
                "planner off",
                "false",
                PORTS,
                "a real ask",
                0,
                (200, &good),
                0,
                Ok(&none),
            ),
            (
                "blank request",
                "true",
                PORTS,
                "   ",
                0,
                (200, &good),
                0,
                Ok(&none),
            ),
            (
                "dispatch depth used up",
                "true",
                PORTS,
                "a real ask",
                2,
                (200, &good),
                0,
                Ok(&none),
            ),
            (
                "one hop is left",
                "true",
                PORTS,
                "a real ask",
                1,
                (200, &good),
                1,
                Ok(&tasks),
            ),
            (
                "model fails",
                "true",
                PORTS,
                "a real ask",
                0,
                (500, &good),
                1,
                Ok(&none),
            ),
            (
                "reply is no JSON",
                "true",
                PORTS,
                "a real ask",
                0,
                (200, "<html>"),
                1,
                Ok(&none),
            ),
            (
                "a port the prompt names is missing",
                "true",
                "agent_pipe = 8640\nllm_light = 8500\n",
                "compare two things",
                0,
                (200, &good),
                0,
                Err("ports.llm_heavy is missing"),
            ),
        ] {
            let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
            let (log, reply) = (seen.clone(), (reply.0, reply.1.to_owned()));
            let router = axum::Router::new().fallback(move |body: String| async move {
                log.lock()
                    .unwrap()
                    .push(serde_json::from_str(&body).unwrap());
                (axum::http::StatusCode::from_u16(reply.0).unwrap(), reply.1)
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await });
            let app = App::for_test(
                &format!("[ports]\n{ports}[dispatch]\nmax_dispatch_depth = 2\n"),
                &[
                    ("MIOS_AGENT_PIPE_PLANNER_ENABLED", enabled),
                    ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", &url),
                    ("MIOS_SWARM_MODEL", "splitter"),
                    ("MIOS_PGVECTOR_ENABLE", "false"),
                ],
            );
            let got = ctx::scope(async {
                for _ in 0..hops {
                    enter_dispatch_hop();
                }
                plan_swarm(&app, ask, &[]).await
            })
            .await;
            match (got, expected) {
                (Err(why), Err(expected)) => assert!(why.contains(expected), "{label}: {why}"),
                (got, expected) => {
                    let expected = expected.map(|tasks| tasks.as_array().unwrap().clone());
                    assert_eq!(got, expected.map_err(String::from), "{label}");
                }
            }
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), asked, "{label}");
            assert!(
                seen.iter().all(|body| body["model"] == "splitter"),
                "{label}"
            );
        }
    }

    #[test]
    fn the_last_messages_go_out_cut_to_size_and_tasks_come_back() {
        let history = json!([
            {"role": "user", "content": "too old"},
            {"role": "user", "content": "u".repeat(600)},
            {"role": "assistant", "content": " é".repeat(300)},
            {"role": "tool", "content": "t"},
            {"role": "user", "content": [{"type": "text"}]},
        ]);
        let ask = "é".repeat(4001);
        let messages = planner_messages("ROSTER", 2, &ask, history.as_array().unwrap());
        let system = py::str(&messages[0]["content"]);
        assert!(system.starts_with("ROSTER\n\n2 agents are available and the dispatcher SPREADS"));
        assert_eq!(
            messages[1..],
            [
                json!({"role": "user", "content": "u".repeat(500)}),
                json!({"role": "assistant", "content": "é ".repeat(110)}),
                json!({"role": "user", "content": "[{'type': 'text'}]"}),
                json!({"role": "user", "content": format!("{} /no_think", "é".repeat(4000))}),
            ]
        );

        let long = "q".repeat(80);
        let given = json!({"subtasks": [
            {"agent": "a", "task": " t1 ", "query": ""}, {"task": ""}, 7,
            {"agent": null, "task": "t2", "query": long},
        ]});
        let answer = format!("<THINK>a\n{{}}</think>\n```json\n{given}\n```\n");
        let parsed: Value = serde_json::from_str(&json_part(&answer)).unwrap();
        assert_eq!(
            Value::from(planned_tasks(&parsed)),
            json!([
                {"target_agent": "a", "refined_text": "t1", "title": "t1"},
                {"target_agent": "", "refined_text": "t2", "title": &long[..72]},
            ])
        );
        assert!(planned_tasks(&json!({"subtasks": "none"})).is_empty());
    }
}
