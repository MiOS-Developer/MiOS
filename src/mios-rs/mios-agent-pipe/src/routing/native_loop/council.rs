// AI-hint: Second opinions on a question: the chosen agents think along while the main lane answers, and may finish a thought once it is done.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/streaming.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use super::{bare, failed, json_headers, prompt, seconds, CouncilLimits, Voice};
use crate::{
    app::App,
    ctx, info, py,
    routing::{
        agent_call::call_agent_complete,
        agentreg::{agent_lane, AgentRegistry},
        lanes_resolver::{cpu_node_base, should_bypass_light_cpu_proxy},
        sse::{visible_thinking_payload, EventParts, EventSink, ParticipantStream},
        turn::live_agent_names,
    },
    streaming::{call_agent_stream, StreamEvent, StreamSink, StreamTag},
};
use futures_util::future::{select_all, BoxFuture};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
};
use tokio::{
    sync::watch,
    time::{sleep_until, timeout_at, Instant},
};

/// What the reviewers are asked.
pub(super) struct Question {
    pub names: Vec<String>,
    pub text: String,
    /// The address of the lane that answers; it is not asked again.
    pub main_endpoint: String,
    pub max_tokens: Option<i64>,
    pub messages: Value,
    pub turn_id: String,
    pub caller_template: Option<Value>,
    /// Some shows what each reviewer says as it says it.
    pub on_event: Option<EventSink>,
}

type Heard = Arc<Mutex<Option<Instant>>>;

struct Review {
    task: ctx::Owned<(String, String)>,
    /// When it last said a word.
    heard: Heard,
    /// Its name and text once it has ended; the inner None when it failed or was cancelled.
    outcome: Option<Option<(String, String)>>,
}

/// Wait until one more review ends.
async fn next(reviews: &mut [Review]) {
    let open: Vec<BoxFuture<()>> = reviews
        .iter_mut()
        .filter(|review| review.outcome.is_none())
        .map(|review| -> BoxFuture<()> {
            Box::pin(async move { review.outcome = Some((&mut review.task).await.ok()) })
        })
        .collect();
    if !open.is_empty() {
        select_all(open).await;
    }
}

fn thinking(reviews: &[Review]) -> bool {
    reviews.iter().any(|review| review.outcome.is_none())
}

/// Wait for the reviews until `until`; past it, keep waiting while one of them said a word within `quiet_s`
/// and `end` is not reached. True when some are still thinking.
async fn while_talking(reviews: &mut [Review], until: Instant, quiet_s: f64, end: Instant) -> bool {
    let quiet = seconds(quiet_s);
    while thinking(reviews) {
        let now = Instant::now();
        let wait = if now < until {
            until
        } else {
            let talking = reviews.iter().any(|review| {
                let heard = *review.heard.lock().unwrap_or_else(PoisonError::into_inner);
                review.outcome.is_none() && heard.is_some_and(|at| now - at < quiet)
            });
            if !talking || now >= end {
                return true;
            }
            end.min(now + quiet)
        };
        let _ = timeout_at(wait, next(reviews)).await;
    }
    false
}

/// Shows a streaming reviewer's words, and notes when it spoke.
struct Words {
    voice: Arc<Voice>,
    heard: Heard,
}

impl StreamSink for Words {
    fn put<'a>(&'a self, event: StreamEvent) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if event.tag == StreamTag::Fragment {
                *self.heard.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
            }
            if matches!(event.tag, StreamTag::Fragment | StreamTag::End) {
                self.voice.relay(&event.data).await;
            }
        })
    }

    /// Optional tool progress is not something the model said.
    fn put_nowait(&self, _: StreamEvent) {}
}

/// The body for one reviewer.
fn request(question: &Question, cfg: &Value, limit: i64) -> Value {
    let mut talk = vec![prompt::note(prompt::REVIEW)];
    talk.extend(
        question
            .messages
            .as_array()
            .into_iter()
            .flatten()
            .filter(|message| {
                (message["role"] == "user" || message["role"] == "assistant")
                    && message["content"].is_string()
            })
            .map(|message| json!({"role": message["role"], "content": message["content"]})),
    );
    if talk.len() == 1 {
        talk.push(json!({"role": "user", "content": question.text}));
    }
    let mut body = json!({
        "model": cfg["model"], "messages": talk, "max_tokens": limit, "stream": false,
        "tool_choice": "none", "store": false,
    });
    if question.on_event.is_some() {
        return visible_thinking_payload(body, Some(cfg), question.caller_template.as_ref());
    }
    body["chat_template_kwargs"] = json!({"enable_thinking": false});
    body
}

async fn review(
    app: Arc<App>,
    name: String,
    cfg: Value,
    body: Value,
    turn_id: String,
    on_event: Option<EventSink>,
    heard: Heard,
) -> (String, String) {
    let Some(send) = on_event else {
        return call_agent_complete(&app, &name, &cfg, &body, &json_headers(), false)
            .await
            .unwrap_or((name, String::new()));
    };
    let stream = ParticipantStream::new(
        &app,
        &turn_id,
        &name,
        &py::str(&cfg["model"]),
        &agent_lane(&app, &cfg),
        "council",
        &py::str_or_empty(&cfg["endpoint"]),
    );
    let voice = Arc::new(Voice::new(&app, send, stream));
    voice.say("start", EventParts::default()).await;
    let words = Arc::new(Words {
        voice: voice.clone(),
        heard,
    });
    let said = call_agent_stream(
        &app,
        &name,
        &cfg,
        &body,
        &json_headers(),
        words,
        false,
        None,
    )
    .await;
    if said.1.is_empty() {
        voice.say("error", failed("review_unavailable")).await;
    } else {
        let parts = EventParts {
            finish_reason: Some("stop"),
            ..Default::default()
        };
        voice.say("done", parts).await;
    }
    said
}

/// Start a review on every named agent that is ready, one per address.
async fn start(app: &Arc<App>, question: &Question, reviews: &mut Vec<Review>) {
    let configured = app.part::<CouncilLimits>().review_max_tokens.max(1);
    let limit = question
        .max_tokens
        .map_or(configured, |asked| configured.min(asked.max(1)));
    let live = live_agent_names(app).await;
    let registry = app.part::<AgentRegistry>().all();
    let mut seen = HashSet::from([bare(&question.main_endpoint).to_owned()]);
    for name in &question.names {
        let Some(cfg) = registry.get(name).filter(|cfg| {
            live.contains(name)
                && cfg["enabled"] != false
                && cfg["fanout"] != false
                && !py::str_or_empty(&cfg["model"]).trim().is_empty()
        }) else {
            continue;
        };
        let endpoint = py::str_or_empty(&cfg["endpoint"]).trim().to_owned();
        let key = bare(&endpoint).to_owned();
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        // The light proxy may only pass this model on to a processor that already takes part.
        if should_bypass_light_cpu_proxy(app, &endpoint, &py::str(&cfg["model"])).await
            && seen.contains(bare(&cpu_node_base(app)))
        {
            continue;
        }
        seen.insert(key);
        let heard = Heard::default();
        let task = ctx::spawn_in_order(review(
            app.clone(),
            name.clone(),
            cfg.clone(),
            request(question, cfg, limit),
            question.turn_id.clone(),
            question.on_event.clone(),
            heard.clone(),
        ));
        reviews.push(Review {
            task,
            heard,
            outcome: None,
        });
    }
}

async fn failed_lane(mut main: watch::Receiver<Option<Main>>) {
    if main
        .wait_for(|end| *end == Some(Main::Failed))
        .await
        .is_err()
    {
        std::future::pending().await
    }
}

/// How the main lane ended.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Main {
    Answered,
    Failed,
}

/// Read-only second opinions beside the main tool loop, as (agent, text). Once the main lane has answered they have
/// `[dispatch].council_settle_s` to finish; when it failed they are stopped at once.
pub(super) async fn reviews(
    app: Arc<App>,
    question: Question,
    mut main: watch::Receiver<Option<Main>>,
) -> Vec<(String, String)> {
    if question.names.is_empty() {
        return Vec::new();
    }
    let limits = app.part::<CouncilLimits>();
    let started = Instant::now();
    let review_end = started + seconds(limits.review_timeout_s);
    let talk_end = started + seconds(limits.review_timeout_s.max(limits.talk_max_s));
    let mut reviews = ctx::LastFirst(Vec::new());
    let mut late = tokio::select! {
        biased;
        ready = timeout_at(review_end, start(&app, &question, &mut reviews)) => ready.is_err(),
        () = failed_lane(main.clone()) => false,
    };
    if !late && !reviews.is_empty() {
        // A lane that is still talking is never cut off by the window alone.
        let mut until = review_end;
        while thinking(&reviews) && Instant::now() < review_end {
            tokio::select! {
                biased;
                _ = main.wait_for(Option::is_some) => {
                    until = review_end.min(Instant::now() + seconds(limits.settle_s));
                    break;
                }
                () = next(&mut reviews) => {}
                () = sleep_until(review_end) => {}
            }
        }
        late = *main.borrow() != Some(Main::Failed)
            && while_talking(&mut reviews, until, limits.quiet_s, talk_end).await;
    }
    if late {
        info!("council: review deadline reached; using completed perspectives");
    }
    // The last one first: a review that still waits for its lane must not get it from one that is stopped.
    for review in reviews.iter_mut().rev() {
        if review.outcome.is_none() {
            review.task.cancel();
            review.outcome = Some((&mut review.task).await.ok());
        }
    }
    reviews
        .drain(..)
        .filter_map(|review| review.outcome.flatten())
        .map(|(name, text)| (name, text.trim().to_owned()))
        .filter(|(_, text)| !text.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::sync::mpsc;

    /// Says a word every 10 ms, `words` times, then ends. One without words thinks for ever.
    fn talker(words: u32) -> Review {
        let heard = Heard::default();
        let word = heard.clone();
        let task = ctx::spawn_owned(async move {
            for _ in 0..words {
                *word.lock().unwrap() = Some(Instant::now());
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if words == 0 {
                std::future::pending::<()>().await;
            }
            ("a".to_owned(), "done".to_owned())
        });
        Review {
            task,
            heard,
            outcome: None,
        }
    }

    #[tokio::test]
    async fn a_reviewer_that_talks_is_not_cut_off_before_the_end() {
        const ENDLESS: u32 = 10_000;
        // Milliseconds until the window ends, how long a pause may be, and the end of all talk.
        for (label, words, (window, quiet_s, end), left, took) in [
            (
                "ends after the window",
                &[15][..],
                (20, 0.1, 5000),
                &[][..],
                100..2000,
            ),
            (
                "beside a silent one",
                &[30, 0],
                (50, 0.1, 5000),
                &[1],
                200..2000,
            ),
            (
                "talks without end",
                &[ENDLESS],
                (20, 0.1, 80),
                &[0],
                70..1000,
            ),
            (
                "no pause is short enough",
                &[ENDLESS],
                (20, 0.0, 5000),
                &[0],
                15..1000,
            ),
        ] {
            let began = Instant::now();
            let soon = |ms| began + Duration::from_millis(ms);
            let mut reviews: Vec<_> = words.iter().map(|words| talker(*words)).collect();
            let late = while_talking(&mut reviews, soon(window), quiet_s, soon(end)).await;
            assert_eq!(late, !left.is_empty(), "{label}");
            let took_ms = began.elapsed().as_millis();
            assert!(took.contains(&took_ms), "{label}: {took_ms} ms");
            for (at, review) in reviews.iter_mut().enumerate() {
                if !left.contains(&at) {
                    let said = review.outcome.clone().unwrap().unwrap();
                    assert_eq!(said, ("a".into(), "done".into()), "{label}");
                    continue;
                }
                assert!(review.outcome.is_none(), "{label}: {at}");
                review.task.cancel();
                next(std::slice::from_mut(review)).await;
                assert_eq!(review.outcome, Some(None), "{label}: {at}");
            }
        }
    }
    /// What each reviewer says cannot be shown; the reviews still end in time, and their lane is let go.
    #[tokio::test]
    async fn a_receiver_that_stopped_reading_does_not_hold_the_reviews() {
        struct Gone(mpsc::UnboundedSender<()>);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (told, mut gone) = mpsc::unbounded_channel();
        let reply = move || {
            let open = Gone(told.clone());
            let words =
                "data: {\"choices\": [{\"index\": 0, \"delta\": {\"content\": \"actual\"}}]}\n\n";
            let said = futures_util::stream::unfold((0, open), move |(at, open)| async move {
                if at > 0 {
                    std::future::pending::<()>().await;
                }
                Some((Ok::<_, std::convert::Infallible>(words), (at + 1, open)))
            });
            std::future::ready(axum::body::Body::from_stream(said))
        };
        let lane = axum::Router::new().route("/v1/chat/completions", axum::routing::post(reply));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, lane).await });
        let limits = "[dispatch]\ncouncil_review_timeout_s = 0.3\ncouncil_talk_max_s = 0.3\ncouncil_review_max_tokens = 8\n";
        let app = App::for_test(limits, &[("MIOS_PGVECTOR_ENABLE", "false")]);
        let cfg = json!({"model": "fixture", "endpoint": endpoint, "lane": "cpu"});
        app.part::<AgentRegistry>().insert("node:x", cfg);
        let question = Question {
            names: vec!["node:x".into()],
            text: "q".into(),
            main_endpoint: "http://127.0.0.1:1/v1".into(),
            max_tokens: None,
            messages: json!([]),
            turn_id: "t".into(),
            caller_template: None,
            on_event: Some(crate::routing::sse::stopped_sink()),
        };
        let (_main, main) = watch::channel(None);
        let soon = Duration::from_secs(5);
        let said = tokio::time::timeout(soon, reviews(app, question, main)).await;
        assert_eq!(said, Ok(Vec::new()));
        let closed = tokio::time::timeout(soon, gone.recv()).await;
        assert_eq!(closed, Ok(Some(())), "the lane was asked and let go");
    }
}
