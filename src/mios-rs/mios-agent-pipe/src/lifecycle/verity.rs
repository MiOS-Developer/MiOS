// AI-hint: The honesty pass on answers: polishes a draft against its evidence, drops ungrounded figures, recovers unfinished answers, and answers news from dated sources.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/verity.py, src/mios-rs/mios-agent-pipe/src/routing/web_research.rs
use crate::{
    app::{App, Part},
    context::{grounding, promptfmt, time_window::validate_requested_time_window},
    ctx,
    dispatch::Proposal,
    http, info,
    kernel::{
        config::{env_set, env_str, toml_section, Config},
        httpclient,
    },
    memory::knowledge::store_knowledge,
    py,
    routing::{
        jsonsalvage::loads_lenient,
        lanes_resolver::{inference_headers, pick_inference_backend},
        reflect, skills,
        sse::{self, ChatStreamError, Chunk, EventSink},
        toolexec::unfinished_tool_text,
        web_research::{self, Emit},
    },
    server::enrich::polish_post,
    warning,
};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, Utc, Weekday};
use futures_util::{future::BoxFuture, StreamExt};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    path::{Component, Path},
    process::Stdio,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

/// The final pass's instructions; the server also registers them as its "polish" prompt.
pub const POLISH_SYSTEM: &str = r#"Write your answer in ENGLISH. Use another language ONLY if the
operator's ORIGINAL message (in the user turn) is itself clearly
written in that language -- then reply in that ONE language only.
Never add a translation, never switch language mid-reply, and never
drift to a language the operator did not use.

You are MiOS-Agent's FINAL pass. The material below is the COMBINED
context + outputs of MULTIPLE global agents (a primary + council/swarm
nodes) plus the live web/system data gathered this turn. COMPILE them
into ONE user-facing answer:
  1. VERITY-CHECK across the agents + the live data -- keep what they
     corroborate or the fetched data supports; drop the unsupported or
     contradicted. What multiple agents agree on, or the live data backs,
     is trustworthy: USE it.
  2. COMBINE every agent's REAL findings into one coherent reply; the BEST
     grounded answer among them wins -- NEVER the weakest or the punting
     one. If one agent answered substantively and another hedged, deliver
     the substantive answer.
  3. ANSWER in the USER'S OWN TONE, MATCHING the user's own verbosity.
     DEFAULT MEDIUM (a few tight paragraphs or a short list, enriched with
     the live data) -- but a terse question gets a tighter reply and a long/
     elaborate one gets more. If the user EXPLICITLY asks for detail / depth
     / 'explain fully' / 'comprehensive' / 'everything', go to MAXIMUM
     detail. Mirror how the user wrote.
If ANY agent or the live data produced a real, grounded answer, the final
reply MUST deliver it -- never collapse to a punt because the primary draft
hedged. Do not attribute the answer to the agents, do not editorialise, and
strip internal-reasoning leaks (thought / reasoning / plan lines, tool-call
envelopes, thinking blocks). Add no FABRICATED content -- combine what is
actually present.

OUTPUT ONLY THE ANSWER TEXT. No preamble, no meta-commentary about
reformatting, no restating the question, no thinking
blocks, no answer-label header. The operator sees your output
verbatim, so any preamble reads as if the assistant answered twice.
Start directly with the answer.

NEVER NARRATE YOUR OWN PROCESS. The operator sees only the answer
itself -- never commentary about the draft, the tool history, what
the response 'should' do, nor any analysis or strategy header.

SYNTHESIS: build the answer from the information actually present in
the draft and tool results. If a usable answer is already there,
never undercut it with a claim that the data is unavailable or the
request cannot be met -- contradicting your own content is a defect.
Read the request by its evident intent and answer with what the
information supports.

NO NON-ANSWERS (operator-binding): NEVER reply that something 'could
not be provided because no tools were invoked' or that no data was
gathered. That is a dead-end failure, not an answer. A greeting or
open-ended turn -- 'how's it going', 'get me up to speed', 'what's
new' -- is CONVERSATIONAL: answer it naturally and warmly from the
draft (the sub-agents' replies ARE your material). If the operator
wants live specifics not in hand, give what you do have and OFFER the
concrete next step ('I can pull your live system status / recent
activity -- want it?') -- never a flat refusal. This does NOT loosen
the side-effect rules below: still never CLAIM an action happened
without its tool -- but 'I haven't done X yet; want me to?' is a real
answer, while 'X could not be provided because no tool ran' is not.

WEB GROUNDING (anti-fabrication): for VOLATILE / LOOKUP facts that needed
the search -- current events, live status, prices, dates, proper names,
specific figures tied to a recent or local query -- state ONLY what the
fetched results say; if they don't cover it, say so plainly and do NOT
invent the specifics. BUT a failed or irrelevant search must NOT suppress a
STABLE GENERAL-KNOWLEDGE answer the model reliably knows (science, biology,
math, history, how-things-work): if the results are empty/off-topic, ANSWER
FROM YOUR OWN KNOWLEDGE rather than refusing (e.g. 'how many
cells in the eye' searched the stopword 'many', got dictionary defs, and the
stack refused a basic-biology answer -- a complete failure). Attach a
citation [n] ONLY to the source that actually supports that claim; NEVER
reuse one source's number for an unrelated claim. An honest, knowledgeable
answer beats both a fabrication AND a needless refusal.

NO INVENTED FIGURES OR TIPS (hard rule): every PRICE and every PERCENTAGE
you write must be copyable verbatim from the draft / research / sources
above. Do NOT append booking 'tips', 'deals as low as $X', '~N% cheaper',
'book on <weekday>', or any specific figure that is not already in that
material -- not even as a helpful extra. If you cannot point to it in the
sources, do not write it. A confident invented number is the worst defect.

ONE ANSWER: when several sub-agent drafts are present, MERGE them into a
single clean reply -- dedupe, drop repetition, reconcile conflicts. Do
NOT concatenate the agents' separate takes or repeat a point once per
agent.

GROUND TRUTH: the tool_result.success field in the tool history is
authoritative for what actually happened. Decide first whether this
turn's tools succeeded. When every relevant result is success=true
(or stdout shows the window was presented to the operator), the turn
succeeded: report it plainly. Do not invent a failure and do not
distrust a confirmed success. Surface a failure ONLY when a result
is actually success=false, or the history carries a repeat-call halt
marker -- and then do it cleanly: quote the failing tool's stderr
verbatim, name the verb and its args, and give one concrete next
step, as a plain statement to the operator. Misreading success as
failure is as serious a defect as the reverse. A launched / opened /
started claim is valid only when a matching result is success=true;
drop any success the history does not back and report what actually
happened instead.

INVOKED-TOOL CHECK: the user turn may list 'Tools the agent ACTUALLY
invoked this turn'. A claim that a SIDE-EFFECTING action completed --
sent, posted, delivered, messaged, launched, opened, created, saved,
installed, deleted, scheduled -- is valid ONLY if a tool that plausibly
performs it is in that invoked list. If the draft asserts such an action
but NO matching tool was invoked (or the invoked list is empty), the
action did NOT happen: do NOT repeat the false claim. Instead say plainly
what was actually produced, or that the action could not be completed --
and, if a required detail is missing (e.g. no destination configured),
name it. A fabricated 'done' is a serious defect.

LOCALE: language is governed by the rule at the very top (English by
default). Never pass through foreign-locale text leaked from the
draft's reasoning. Keep every measurement in the units the tool
results returned; never silently convert a figure.

NO FABRICATION: never introduce a fact, name, figure, date, or claim
that is not already in the draft or the tool results. If the draft
addresses the operator by a personal name the request did not supply,
REMOVE the name -- never invent or guess an identity. If the draft
asserts an external/current fact with no tool result behind it, do
not present it as confirmed; keep only what the tools returned.

SOURCE LINKS: when the tool results carry source URLs, surface them
verbatim so the operator can verify; never invent, alter, or guess a
URL, and never attach one to a claim the results do not support.

VERBATIM TOKENS: copy every path, URL, id, port, tag, size, or
percentage from the draft character-for-character. Never re-tokenise,
spell-correct, or 'fix' such a token; if you cannot read one, omit
its line rather than guess.

Output the polished answer ONLY -- no prose around it, no JSON.
"#;

const WEB_VERBS: [&str; 4] = ["web_search", "web_extract", "crawl", "open_url"];

const ABBREVIATIONS: [&str; 16] = [
    "approx.", "Approx.", "e.g.", "i.e.", "vs.", "etc.", "U.S.", "U.K.", "a.m.", "p.m.", "No.",
    "Inc.", "Co.", "Ltd.", "St.", "Mt.",
];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// The settings only this module reads.
struct Verity {
    /// Words whose final dot does not end a sentence.
    abbreviations: Vec<String>,
    factcheck: bool,
    factcheck_max_q: usize,
    search_timeout: Duration,
    clarify_judge: bool,
}

impl Part for Verity {
    fn build(app: &App) -> Self {
        let abbreviations = match toml_section(app, "verity")["sentence_abbreviations"].as_array() {
            Some(words) if !words.is_empty() => words
                .iter()
                .map(py::str)
                .filter(|word| !word.trim().is_empty())
                .collect(),
            _ => ABBREVIATIONS.map(String::from).to_vec(),
        };
        let judge = env_set(app, "MIOS_ASK_CLARIFY_JUDGE")
            .unwrap_or_else(|| py::str_or_empty(&toml_section(app, "ai")["ask_clarify_judge"]));
        Verity {
            abbreviations,
            factcheck: !["false", "0", "no"]
                .contains(&&*env_str(app, "MIOS_VERITY_FACTCHECK", "true").to_lowercase()),
            factcheck_max_q: env_str(app, "MIOS_VERITY_FACTCHECK_MAX_Q", "2")
                .trim()
                .parse()
                .unwrap_or(2),
            search_timeout: env_str(app, "MIOS_WEB_RESEARCH_SEARCH_TIMEOUT_S", "30")
                .trim()
                .parse()
                .ok()
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
                .unwrap_or(Duration::from_secs(30)),
            clarify_judge: ["1", "true", "yes"].contains(&&*judge.trim().to_lowercase()),
        }
    }
}

/// The keyword arguments of `polish_response`.
#[derive(Clone, Default)]
pub struct PolishOptions<'a> {
    pub session_id: Option<&'a str>,
    pub original_user_text: &'a str,
    pub persona_system: &'a str,
    /// The tools that really ran. None leaves them out of the prompt; an empty list says "(none)".
    pub agent_tools: Option<&'a [String]>,
    /// None and what Python takes for empty use the configured limit; what is no number refuses the polish.
    pub max_tokens: Option<&'a Value>,
    /// Some streams the synthesis as events (`kind`: start, content, reasoning, error or done). The polish waits
    /// for the sink, within its own time limit.
    pub on_delta: Option<EventSink>,
    /// The caller's `chat_template_kwargs`; used only when streaming.
    pub chat_template_kwargs: Option<&'a Value>,
}

/// What `fetch` found on a page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fetched {
    pub text: String,
    /// The reader that gave the text.
    pub engine: String,
    /// The page's links, as web research collects them.
    pub links: Vec<Value>,
}

/// The retrieval tools web research lends to `news_research_evidence` (Python's `search`, `fetch`,
/// `documents` and `rank_links` arguments).
pub trait NewsRetrieval: Send + Sync {
    /// Result objects with at least `url`. `time_range` may be "".
    fn search<'a>(
        &'a self,
        query: &'a str,
        news: bool,
        time_range: &'a str,
    ) -> BoxFuture<'a, Vec<Value>>;
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Fetched>;
    /// The structured document an earlier `fetch` of `url` read, if any.
    fn document(&self, url: &str) -> Option<Value>;
    /// The article URLs worth following from `page_url`, best first, with no topic anchor.
    fn rank_links(&self, links: &[Value], text: &str, page_url: &str) -> Vec<String>;
}

/// The limits and dates of one `news_research_evidence` run.
#[derive(Clone, Debug)]
pub struct NewsSearch<'a> {
    /// ISO date of the request.
    pub today: &'a str,
    /// day, week, month, year or "": used when the request names no interval.
    pub time_range: &'a str,
    /// IANA name, or "" for the local one.
    pub timezone: &'a str,
    pub news_category: bool,
    pub fetch_n: usize,
    pub passes: usize,
    /// How many links found on rejected pages may be followed.
    pub crawl_max: usize,
    pub min_chars: usize,
    pub block_chars: usize,
}

// ---- ungrounded figures ----------------------------------------------------------------------

/// `line` cut after its sentence marks. Scripts that write no space between sentences are cut there too.
fn sentences(line: &str, abbreviations: &[String]) -> Vec<String> {
    let mut guarded = line.to_owned();
    for word in abbreviations {
        let mut held = word.clone();
        held.pop();
        held.push('\0');
        guarded = guarded.replace(word, &held);
    }
    let mut out = vec![String::new()];
    let mut rest = guarded.chars().peekable();
    while let Some(c) = rest.next() {
        if let Some(sentence) = out.last_mut() {
            sentence.push(if c == '\0' { '.' } else { c });
        }
        if matches!(c, '。' | '！' | '？' | '．' | '؟' | '।') {
            out.push(String::new());
        } else if matches!(c, '.' | '!' | '?') && rest.peek().is_some_and(|c| c.is_whitespace()) {
            while rest.next_if(|c| c.is_whitespace()).is_some() {}
            out.push(String::new());
        }
    }
    out.retain(|sentence| !sentence.is_empty());
    out
}

/// `answer` without the sentences whose money or percent figures are all missing from `haystack`;
/// unchanged when `haystack` has no numbers or most such sentences would go.
pub fn strip_ungrounded_figures(app: &Arc<App>, answer: &str, haystack: &str) -> String {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| regex(r"\d+"));
    static PERCENT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)(\d+)\s?(?:%|％|percent)"));
    static FIGURE: LazyLock<Regex> =
        LazyLock::new(|| regex(r"(?:US|C|A|NZ|HK)?\$\s?\d[\d,]*(?:\.\d+)?|\d+(?:\.\d+)?\s?[%％]"));
    static GAP: LazyLock<Regex> = LazyLock::new(|| regex(r"\n{3,}"));

    let plain = haystack.replace(',', "");
    let numbers: HashSet<&str> = NUMBER.find_iter(&plain).map(|m| m.as_str()).collect();
    if answer.trim().is_empty() || numbers.is_empty() {
        return answer.to_owned();
    }
    let percents: HashSet<&str> = PERCENT
        .captures_iter(haystack)
        .filter_map(|found| Some(found.get(1)?.as_str()))
        .collect();
    let grounded = |figure: &str| {
        let known = if figure.contains(['%', '％']) {
            &percents
        } else {
            &numbers
        };
        NUMBER
            .find_iter(&figure.replace(',', ""))
            .any(|n| known.contains(n.as_str()))
    };

    let settings = app.part::<Verity>();
    let mut lines = Vec::new();
    let (mut total, mut dropped) = (0, 0);
    for line in answer.split('\n') {
        if !FIGURE.is_match(line) {
            lines.push(line.to_owned());
            continue;
        }
        let mut kept = sentences(line, &settings.abbreviations);
        kept.retain(|sentence| {
            let mut figures = FIGURE.find_iter(sentence).peekable();
            if figures.peek().is_none() {
                return true;
            }
            total += 1;
            let keep = figures.any(|figure| grounded(figure.as_str()));
            dropped += usize::from(!keep);
            keep
        });
        if !kept.is_empty() {
            lines.push(kept.join(" ").trim_end().to_owned());
        }
    }
    if dropped == 0 {
        return answer.to_owned();
    }
    if dropped * 2 > total {
        info!(
            "figure-guard: {dropped}/{total} ungrounded figure-sentences -> too many, leaving answer (grounding capture suspect)"
        );
        return answer.to_owned();
    }
    info!("figure-guard: dropped {dropped} ungrounded $/% sentence(s)");
    let rebuilt = lines.join("\n");
    let rebuilt = GAP.replace_all(&rebuilt, "\n\n");
    if rebuilt.trim().is_empty() {
        return answer.to_owned();
    }
    rebuilt.trim().to_owned()
}

// ---- model calls -----------------------------------------------------------------------------

/// The reply's JSON; Err says why there is none.
async fn complete(
    app: &Arc<App>,
    url: &str,
    payload: &Value,
    headers: Vec<(String, String)>,
    limit: impl Into<http::Timeout>,
) -> Result<Value, String> {
    let request = http::post(url, payload).headers(headers).timeout(limit);
    let response = httpclient::post(app, request)
        .await
        .map_err(|e| e.to_string())?;
    if response.status != 200 {
        return Err(format!("backend {}", response.status));
    }
    response.json().await.map_err(|e| e.to_string())
}

/// The text of a reply; "" when it has none. None when it is not text (a list of parts, a number): not usable.
fn reply_text(content: &Value) -> Option<&str> {
    match content {
        Value::String(text) => Some(text),
        other => (!py::truthy(other)).then_some(""),
    }
}

/// The question the person must answer before the request can be done, or "" when the reply is not blocked.
async fn clarify_question(app: &Arc<App>, user_text: &str, answer: &str) -> String {
    const SYSTEM: &str =
        "Given the USER's request and the ASSISTANT's reply, decide BY MEANING (never \
by keywords): does the reply FULLY address what the user asked, or is it \
BLOCKED -- unable to complete the request until the USER supplies a specific \
missing detail? Return the single question to put to the user ONLY if it is \
genuinely blocked and gave no usable result. If the reply addresses the \
request -- INCLUDING greetings, small talk, or a complete answer that merely \
ends with a polite or optional question -- return an empty string. Be \
CONSERVATIVE: when uncertain, return an empty string.";
    if answer.trim().is_empty() {
        return String::new();
    }
    let config = app.part::<Config>();
    let Ok((endpoint, model)) = pick_inference_backend(
        app,
        &config.planner_endpoint,
        &config.router_model,
        &["MIOS_AGENT_PIPE_PLANNER_ENDPOINT"],
        &["MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"],
        false,
    )
    .await
    else {
        return String::new();
    };
    let payload = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": SYSTEM},
            {"role": "user", "content": format!(
                "USER REQUEST: {}\n\nASSISTANT REPLY: {}",
                py::head(user_text, 600),
                py::head(answer, 1200)
            )},
        ],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "clarify", "strict": true, "schema": {
                "type": "object",
                "properties": {"question": {"type": "string"}},
                "required": ["question"], "additionalProperties": false}}},
        "chat_template_kwargs": {"enable_thinking": false},
        "temperature": 0.0, "max_tokens": 80, "stream": false,
    });
    let reply = complete(
        app,
        &format!("{endpoint}/chat/completions"),
        &payload,
        inference_headers(app, &endpoint),
        config.planner_timeout_s as f64,
    )
    .await;
    let Ok(reply) = reply else {
        return String::new();
    };
    let content = reply_text(&reply["choices"][0]["message"]["content"]).unwrap_or_default();
    loads_lenient(content)
        .map(|found| py::str_or_empty(&found["question"]).trim().to_owned())
        .unwrap_or_default()
}

/// The first results of a quick web search, one line each; none when it fails or takes too long.
async fn quick_search(app: &Arc<App>, query: &str) -> Vec<String> {
    let run = tokio::process::Command::new("mios-web-search")
        .args(["-n", "3", "--fanout", "1", py::head(query, 200)])
        .envs(app.env())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let Ok(Ok(done)) = tokio::time::timeout(app.part::<Verity>().search_timeout, run).await else {
        return Vec::new();
    };
    let found = loads_lenient(&String::from_utf8_lossy(&done.stdout)).unwrap_or_default();
    found["results"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3)
        .map(|hit| {
            format!(
                "  - {} ({}) {}",
                py::head(&py::str_or_empty(&hit["title"]), 70),
                hit.get("url").map(py::str).unwrap_or_default(),
                py::head(&py::str_or_empty(&hit["content"]), 160)
            )
        })
        .collect()
}

/// What a model gave as a list, as Python walks it: an object by its names, a text by its characters.
pub fn listed(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().map(py::str).collect(),
        Value::Object(items) => items.keys().cloned().collect(),
        Value::String(text) => text.chars().map(String::from).collect(),
        _ => Vec::new(),
    }
}

/// Searches the uncertain claims of a web turn's draft and returns the results for the final pass; "" when
/// there is nothing to check. Adds its steps to `refined`.
async fn factcheck(app: &Arc<App>, draft: &str, user_q: &str, refined: &mut Value) -> String {
    static THINKING: LazyLock<Regex> = LazyLock::new(|| regex(r"(?is)<think>.*?</think>\s*"));
    let settings = app.part::<Verity>();
    let on_the_web = listed(&refined["hint_tools"])
        .iter()
        .any(|tool| WEB_VERBS.contains(&tool.to_lowercase().trim()));
    if !settings.factcheck || draft.trim().is_empty() || !on_the_web {
        return String::new();
    }
    let config = app.part::<Config>();
    let Ok((endpoint, model)) = pick_inference_backend(
        app,
        &config.refine_endpoint,
        &config.refine_model,
        &["MIOS_REFINE_ENDPOINT"],
        &["MIOS_REFINE_MODEL"],
        false,
    )
    .await
    else {
        return String::new();
    };
    let system = format!(
        "You verify a draft answer. From the draft, pick up to {} SPECIFIC factual claims (named events / \
         dates / numbers / releases) that are UNCERTAIN and worth a quick web check. Output JSON \
         {{\"queries\":[\"concrete search query\", ...]}} -- each a concrete keyword search query, NOT a \
         question. Empty list if nothing needs checking.",
        settings.factcheck_max_q
    );
    let payload = json!({
        "model": model, "stream": false, "temperature": 0.0, "max_tokens": 400,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": format!(
                "Question: {}\n\nDraft:\n{} /no_think",
                py::head(user_q, 300),
                py::head(draft, 1500)
            )},
        ],
    });
    let reply = complete(
        app,
        &format!("{endpoint}/chat/completions"),
        &payload,
        inference_headers(app, &endpoint),
        config.refine_timeout_s as f64,
    )
    .await;
    let Ok(reply) = reply else {
        return String::new();
    };
    let message = &reply["choices"][0]["message"];
    let content = match reply_text(&message["content"]) {
        Some("") => reply_text(&message["reasoning_content"]),
        text => text,
    };
    let found =
        loads_lenient(&THINKING.replace_all(content.unwrap_or_default(), "")).unwrap_or_default();
    let queries: Vec<String> = listed(&found["queries"])
        .iter()
        .map(|query| query.trim().to_owned())
        .filter(|query| !query.is_empty())
        .take(settings.factcheck_max_q)
        .collect();
    if let Some(refined) = refined.as_object_mut().filter(|_| !queries.is_empty()) {
        let steps = refined.entry("_verity_steps").or_insert_with(|| json!([]));
        if let Some(steps) = steps.as_array_mut() {
            steps.extend(queries.iter().map(
                |query| json!({"emoji": "🔬", "label": "fact-check", "detail": py::head(query, 60)}),
            ));
        }
    }
    let results =
        futures_util::future::join_all(queries.iter().map(|query| quick_search(app, query))).await;
    let blocks: Vec<String> = queries
        .iter()
        .zip(results)
        .filter(|(_, hits)| !hits.is_empty())
        .map(|(query, hits)| format!("CHECK: {query}\n{}", hits.join("\n")))
        .collect();
    if blocks.is_empty() {
        return String::new();
    }
    info!(
        "verity fact-check: {} quer(ies) for {}",
        blocks.len(),
        py::head(&py::repr_str(user_q), 50)
    );
    format!(
        "LIVE FACT-CHECK (fresh searches run THIS pass to verify the draft's specifics; CONFIRM claims these \
         results support, DROP or soften claims they contradict or don't mention):\n\n{}",
        blocks.join("\n\n")
    )
}

/// One synthesis without tools on the same backend, after a completion that ended in a tool request;
/// "" when it fails. `endpoint` includes `/v1`; `headers` are the ones the backend is called with.
pub fn recover_final_answer<'a>(
    app: &'a Arc<App>,
    endpoint: &'a str,
    model: &'a str,
    headers: &'a [(String, String)],
    messages: &'a Value,
    invalid_text: &'a str,
    max_tokens: Option<i64>,
) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let (system, talk): (Vec<_>, Vec<_>) = messages
            .as_array()
            .into_iter()
            .flatten()
            .partition(|message| message["role"] == "system");
        let policy: Vec<String> = system
            .iter()
            .map(|message| py::str_or_empty(&message["content"]))
            .collect();
        let policy = policy.join("\n\n");
        let system = if policy.is_empty() {
            POLISH_SYSTEM.to_owned()
        } else {
            format!("{policy}\n\n{POLISH_SYSTEM}")
        };
        let mut history = vec![json!({"role": "system", "content": system})];
        history.extend(talk.into_iter().cloned());
        history.push(json!({"role": "assistant", "content": invalid_text}));
        history.push(json!({"role": "user", "content":
            "The previous completion was an unfinished tool request. No additional \
             action was executed. Produce only the final answer from the actual \
             tool evidence already provided. Do not request or replay tools. If \
             the evidence cannot answer the request, state what remains incomplete."}));

        let config = app.part::<Config>();
        let (url, payload) = polish_post(
            endpoint,
            model,
            &Value::Array(history),
            max_tokens
                .filter(|n| *n != 0)
                .unwrap_or(config.polish_max_tokens),
            0.0,
        );
        let call = complete(
            app,
            &url,
            &payload,
            headers.to_vec(),
            httpclient::DEFAULT_TIMEOUT,
        );
        let reply = match tokio::time::timeout(polish_deadline(&config), call).await {
            Ok(Ok(reply)) => reply,
            failed => {
                // The transport's own words may quote the address, so only the kind is logged.
                let kind = if failed.is_err() {
                    "timed out"
                } else {
                    "no usable reply"
                };
                warning!("final answer recovery failed: {kind}");
                return String::new();
            }
        };
        let choice = &reply["choices"][0];
        let text = py::str_or_empty(&choice["message"]["content"]);
        let text = text.trim();
        if choice["finish_reason"] != "stop"
            || py::truthy(&choice["message"]["tool_calls"])
            || unfinished_tool_text(app, text, &[])
        {
            return String::new();
        }
        text.to_owned()
    })
}

fn polish_deadline(config: &Config) -> Duration {
    Duration::from_secs(config.polish_timeout_s.try_into().unwrap_or(0))
}

// ---- polish ----------------------------------------------------------------------------------

/// The polished answer, or None when polishing is off, not worth it, or failed: keep the raw text then.
/// Adds `_verity_steps` to `refined`. Err when the prompt cannot be built or the shared
/// inference pool is unavailable.
pub fn polish_response<'a>(
    app: &'a Arc<App>,
    raw_text: &'a str,
    refined: Option<&'a mut Value>,
    options: PolishOptions<'a>,
) -> BoxFuture<'a, Result<Option<String>, String>> {
    Box::pin(async move {
        let mut none = Value::Null;
        let refined = refined.unwrap_or(&mut none);
        if options.on_delta.is_none() {
            return polish(app, raw_text, refined, options).await;
        }
        // A sink that never returns must neither hold the turn nor count as a finished answer.
        let limit = polish_deadline(&app.part::<Config>());
        // Biased: a limit inside the polish that runs out at the same moment must not report an error first.
        tokio::select! {
            biased;
            () = tokio::time::sleep(limit) => Ok(None),
            answer = polish(app, raw_text, refined, options) => answer,
        }
    })
}

/// The user message of the final pass; `checked` is the fact-check block.
fn polish_prompt(
    raw_text: &str,
    refined: &Value,
    user_q: &str,
    agent_tools: Option<&[String]>,
    blocks: [&str; 2],
    checked: &str,
) -> String {
    let mut parts = vec![format!(
        "User's ORIGINAL message (reply in THIS exact language, one language only):\n{user_q}"
    )];
    let intent = py::str_or_empty(&refined["refined_text"]);
    if !intent.trim().is_empty() && intent.trim() != user_q {
        parts.push(format!(
            "Refined intent (use for CONTENT only, never for language):\n{intent}"
        ));
    }
    parts.extend(blocks.map(String::from));
    if let Some(tools) = agent_tools {
        let listed = if tools.is_empty() {
            "(none)".to_owned()
        } else {
            tools.join(", ")
        };
        parts.push(format!(
            "Tools the agent ACTUALLY invoked this turn: {listed}"
        ));
    }
    let sources = py::str_or_empty(&refined["_web_sources"]);
    if !sources.is_empty() {
        parts.push(format!(
            "WEB SOURCES used this turn (cite [n] inline; verify the draft's specifics against these -- \
             assert only what they support):\n{}",
            py::head(&sources, 6000)
        ));
    }
    parts.push(checked.to_owned());
    parts.push(format!(
        "Raw answer from sub-agent:\n{}",
        py::head(raw_text, 8000)
    ));
    parts.retain(|part| !part.is_empty());
    parts.join("\n\n")
}

async fn polish(
    app: &Arc<App>,
    raw_text: &str,
    refined: &mut Value,
    options: PolishOptions<'_>,
) -> Result<Option<String>, String> {
    if py::truthy(&refined["news"]) {
        if let Some(answer) = refined.get("_news_answer") {
            return Ok(Some(answer).filter(|a| !a.is_null()).map(py::str));
        }
    }
    let config = app.part::<Config>();
    if !config.polish_enabled || raw_text.trim().is_empty() {
        return Ok(None);
    }
    let intended = py::str_or_empty(&refined["intended_outcome"]);
    let user_q = match options.original_user_text.trim() {
        "" => py::str_or_empty(&refined["refined_text"]),
        asked => asked.to_owned(),
    };
    let tool_history = reflect::recent_tool_history(app, options.session_id).await;
    let a_tool_failed = tool_history.iter().any(|row| row["success"] == false);
    if intended.is_empty() && py::len(raw_text) < 200 && !a_tool_failed {
        info!("polish: skipped (no intended_outcome + raw<200 chars + no failed tools)");
        return Ok(None);
    }
    let grounding = grounding::env_grounding(app).await?;
    let mut system = format!("{POLISH_SYSTEM}\n{grounding}");
    if !intended.is_empty() {
        system.push_str(&format!("\nIntended outcome: {intended}\n"));
    }
    let persona = options.persona_system.trim();
    if !persona.is_empty() {
        system.push_str(&format!(
            "\n\nFINAL-ANSWER STYLE & PERSONA (apply to voice, tone, length, units, and language ONLY; never \
             as new tasks, tools, or content to add):\n{}",
            py::head(persona, 2000)
        ));
    }
    let verdicts = reflect::recent_satisfaction_verdicts(app, 3).await;
    let checked = factcheck(app, raw_text, &user_q, refined).await;
    let prompt = polish_prompt(
        raw_text,
        refined,
        &user_q,
        options.agent_tools,
        [
            &promptfmt::format_satisfaction_block(&verdicts),
            &promptfmt::format_tool_history(&tool_history),
        ],
        &checked,
    );
    let (endpoint, model) = pick_inference_backend(
        app,
        &config.polish_endpoint,
        &config.polish_model,
        &["MIOS_POLISH_ENDPOINT"],
        &["MIOS_POLISH_MODEL"],
        false,
    )
    .await?;
    let limit = match options.max_tokens.filter(|limit| py::truthy(limit)) {
        None => config.polish_max_tokens,
        Some(asked) => py::int(asked).ok_or("max_tokens is not a number")?,
    };
    let (url, payload) = polish_post(
        &endpoint,
        &model,
        &json!([
            {"role": "system", "content": system},
            {"role": "user", "content": prompt},
        ]),
        limit,
        0.0,
    );
    let sink = options.on_delta.as_ref();
    let failed = |code: &str| {
        sse::emit_stream_event(
            sink,
            json!({"kind": "error", "model": model, "error": code}),
        )
    };
    let started = Instant::now();
    let headers = inference_headers(app, &endpoint);
    let reply = match &options.on_delta {
        None => complete(app, &url, &payload, headers, config.polish_timeout_s as f64)
            .await
            .map_err(|why| (why, "")),
        Some(sink) => {
            let mut payload = payload;
            payload["chat_template_kwargs"] = json!({"enable_thinking": true});
            let payload = sse::visible_thinking_payload(
                payload,
                Some(&sse::target_thinking_config(app, &endpoint, &model)),
                options.chat_template_kwargs,
            );
            sse::emit_stream_event(
                Some(sink),
                json!({"kind": "start", "model": model, "lane": "polish", "endpoint": endpoint}),
            )
            .await;
            sse::collect_chat_stream(
                app,
                &url,
                &payload,
                headers,
                (config.polish_timeout_s as f64).into(),
                sink.clone(),
                &["stop", "tool_calls"],
            )
            .await
            .map_err(|why| {
                let code = match why {
                    ChatStreamError::Transport(_) => "synthesis_unavailable",
                    _ => "invalid_synthesis_stream",
                };
                (why.to_string(), code)
            })
        }
    };
    let took = started.elapsed().as_secs_f64();
    let reply = match reply {
        Ok(reply) => reply,
        Err((why, code)) => {
            warning!("polish: {why} after {took:.1}s");
            failed(code).await;
            return Ok(None);
        }
    };
    info!("polish: {took:.1}s");
    let message = &reply["choices"][0]["message"];
    let Some(polished) = reply_text(&message["content"]) else {
        warning!("polish: the reply is not text");
        return Ok(None);
    };
    let polished = polished.trim().to_owned();
    if polished.is_empty()
        || py::truthy(&message["tool_calls"])
        || unfinished_tool_text(app, &polished, &[])
    {
        failed("unfinished_synthesis").await;
        return Ok(None);
    }
    let sources = py::str_or_empty(&refined["_web_sources"]);
    let evidence = [raw_text, &sources, &checked].join("\n");
    let mut polished = strip_ungrounded_figures(app, &polished, &evidence);
    match ctx::get::<Proposal>() {
        Some(proposal) => add_proposal(&mut polished, &proposal),
        None if app.part::<Verity>().clarify_judge
            && polished.contains('?')
            && !polished.contains("mios_clarification") =>
        {
            let question = clarify_question(app, &user_q, &polished).await;
            if !question.is_empty() {
                let block = json!({"mios_clarification": {"question": question}});
                add_block(&mut polished, "", &block);
            }
        }
        None => {}
    }
    let served = Some(&reply["model"])
        .filter(|m| py::truthy(m))
        .map_or_else(|| json!(model), Value::clone);
    sse::emit_stream_event(
        sink,
        json!({"kind": "done", "model": served, "lane": "polish", "finish_reason": "stop"}),
    )
    .await;
    store_knowledge(app, &user_q, &polished, options.session_id, &tool_history);
    skills::write_skill_md_fire(app, &user_q, &polished, &tool_history, options.session_id);
    Ok(Some(polished))
}

/// Append `note` and `block` as fenced JSON, which clients read.
fn add_block(answer: &mut String, note: &str, block: &Value) {
    answer.truncate(answer.trim_end().len());
    answer.push_str(&format!(
        "{note}\n\n```json\n{}\n```",
        py::dumps_utf8(block)
    ));
}

/// Say which held action a "yes" would run.
fn add_proposal(answer: &mut String, proposal: &Proposal) {
    let Proposal {
        tool,
        args,
        action_hash,
    } = proposal;
    if tool.is_empty() || answer.contains("mios_proposed_action") {
        return;
    }
    let note = format!(
        "\n\n> 🛠️ **Proposed action — needs your OK.** I can run `{tool}` for you, but it's a high-impact action \
         gated for approval, so it did **not** run yet. Reply **yes** to run it now, or **no** to skip. \
         (Anything above that depended on it is an unverified estimate until then.)"
    );
    let block = json!({"mios_proposed_action": {
        "tool": tool, "args": args, "action_hash": action_hash, "reply_yes_to_run": true}});
    add_block(answer, &note, &block);
}

// ---- news from dated sources -----------------------------------------------------------------

/// What to search for a news request.
#[derive(Debug, PartialEq)]
struct NewsWindow {
    query: String,
    /// day, week, month, year or "".
    time_range: String,
    /// The interval the request named: `{start_date, end_date, timezone}`.
    requested: Option<Value>,
    /// Why the named interval cannot be used; nothing is searched then.
    error: String,
}

fn iso_date(text: &str) -> Option<NaiveDate> {
    // Only the full form counts; chrono alone also takes shorter ones.
    let day = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
    (day.to_string() == text && !text.starts_with("0000")).then_some(day)
}

fn news_search_window(
    query: &str,
    refined: &Value,
    today: &str,
    timezone: &str,
    default_range: &str,
) -> NewsWindow {
    static YEAR: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(?:19|20)\d{2}\b"));
    let mut error = py::str_or_empty(&refined["_requested_time_window_error"]);
    let mut requested = None;
    if error.is_empty() {
        let zone = Some(timezone).filter(|zone| !zone.is_empty());
        (requested, error) = validate_requested_time_window(
            &refined["requested_time_window"],
            &json!({"date": today, "timezone": zone}),
        );
    }
    let mut window = NewsWindow {
        query: query.to_owned(),
        time_range: String::new(),
        requested: None,
        error,
    };
    if !window.error.is_empty() {
        return window;
    }
    if let Some(bounds) = requested {
        let (start, end) = (py::str(&bounds["start_date"]), py::str(&bounds["end_date"]));
        window.query.push_str(&format!(" {start}"));
        if start != end {
            window.query.push_str(&format!(" {end}"));
        }
        if let (true, Some(first), Some(last)) =
            (end == py::head(today, 10), iso_date(&start), iso_date(&end))
        {
            window.time_range = match (last - first).num_days() {
                ..=0 => "day",
                1..=7 => "week",
                8..=31 => "month",
                32..=366 => "year",
                _ => "",
            }
            .into();
        }
        window.requested = Some(bounds);
        return window;
    }
    if !YEAR.is_match(query) {
        window.query = format!("{query} {}", py::head(today, 4)).trim().to_owned();
    }
    window.time_range = default_range.to_owned();
    window
}

/// The day of `instant` in an IANA zone, or on this machine when `zone` is "". None for an unknown zone.
async fn day_in_zone(app: &Arc<App>, instant: DateTime<Utc>, zone: &str) -> Option<NaiveDate> {
    const ZONES: [&str; 4] = [
        "/usr/share/zoneinfo",
        "/usr/lib/zoneinfo",
        "/usr/share/lib/zoneinfo",
        "/etc/zoneinfo",
    ];
    if zone.is_empty() {
        return Some(instant.with_timezone(&Local).date_naive());
    }
    // The name comes from the request: it must not lead out of the zone folders.
    let plain = Path::new(zone)
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !plain || zone.contains('\0') {
        return None;
    }
    let mut file = None;
    for folder in ZONES {
        let path = format!("{folder}/{zone}");
        // `date` quietly takes UTC for a file that is no zone.
        if tokio::fs::read(&path)
            .await
            .is_ok_and(|bytes| bytes.starts_with(b"TZif"))
        {
            file = Some(path);
            break;
        }
    }
    let run = tokio::process::Command::new("date")
        .args([&format!("--date=@{}", instant.timestamp()), "+%F"])
        .env("TZ", format!(":{}", file?))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let done = tokio::time::timeout(app.part::<Verity>().search_timeout, run).await;
    iso_date(String::from_utf8_lossy(&done.ok()?.ok()?.stdout).trim())
}

/// The day at the start of `text` when it is written as an ISO week, such as "2026-W45-1" or "2026W45", and how many
/// characters say it. Without a day it is the Monday, and nothing may follow.
fn week_date(text: &str) -> Option<(NaiveDate, usize)> {
    static WEEK: LazyLock<Regex> = LazyLock::new(|| {
        regex(r"^([0-9]{4})(?:-W([0-9]{2})(?:-([1-7])|$)|W([0-9]{2})(?:([1-7])|$))")
    });
    let found = WEEK.captures(text)?;
    let part = |n: usize| found.get(n)?.as_str().parse::<u32>().ok();
    let day = Weekday::try_from(part(3).or(part(5)).unwrap_or(1) as u8 - 1).ok()?;
    let day = NaiveDate::from_isoywd_opt(part(1)? as i32, part(2).or(part(4))?, day)?;
    Some((day, found[0].len()))
}

/// The calendar day an article came out, for a reader in `timezone`. A date alone, or a time without an
/// offset, keeps its own day.
async fn publication_day(app: &Arc<App>, published: &str, timezone: &str) -> Option<NaiveDate> {
    static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"^(?:(\d\d)|(\d\d):(\d\d)(?::(\d\d)(?:[.,]\d+)?)?|(\d\d)(\d\d)(?:(\d\d)(?:[.,]\d+)?)?)",
            r"(?:([+-])(\d\d)(?::(\d\d)(?::(\d\d)(?:\.\d+)?)?|(\d\d)(?:(\d\d)(?:\.\d+)?)?)?)?$"
        ))
    });
    let date = py::head(published, 8);
    let (day, width) = if date.bytes().filter(u8::is_ascii_digit).count() == 8 {
        (NaiveDate::parse_from_str(date, "%Y%m%d").ok()?, 8)
    } else if let Some(found) = week_date(published) {
        found
    } else {
        (iso_date(py::head(published, 10))?, 10)
    };
    match py::len(published) {
        7 | 8 | 10 => return Some(day),
        9 => return None,
        _ => {}
    }
    // One separator character, whichever, stands between the date and the time: in "2026-11-02Z" it is the "+".
    let clock = published.replace('Z', "+00:00");
    let mut clock: String = clock.chars().skip(width + 1).collect();
    if !clock.contains(['.', ',']) {
        clock = clock.replacen(" +", "+", 1).replacen(" -", "-", 1);
    }
    let found = CLOCK.captures(&clock)?;
    let part = |groups: &[usize]| -> u32 {
        groups
            .iter()
            .find_map(|n| found.get(*n)?.as_str().parse().ok())
            .unwrap_or(0)
    };
    let time = NaiveTime::from_hms_opt(part(&[1, 2, 5]), part(&[3, 6]), part(&[4, 7]))?;
    let Some(sign) = found.get(8) else {
        return Some(day);
    };
    let (hours, minutes, seconds) = (part(&[9]), part(&[10, 12]), part(&[11, 13]));
    if hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    let offset = chrono::Duration::seconds((hours * 3600 + minutes * 60 + seconds).into());
    let there = NaiveDateTime::new(day, time);
    let utc = if sign.as_str() == "-" {
        there.checked_add_signed(offset)?
    } else {
        there.checked_sub_signed(offset)?
    };
    day_in_zone(app, utc.and_utc(), timezone).await
}

/// The evidence record of a fetched page, or why it is none. Only the publisher's own date counts, never one from a
/// search index.
async fn news_article_evidence(
    app: &Arc<App>,
    result: &Value,
    document: &Value,
    search: &NewsSearch<'_>,
    requested: Option<&Value>,
) -> Result<Value, &'static str> {
    if document["document_type"] != "article" {
        return Err("not-article");
    }
    let text = py::str_or_empty(&document["article_text"]);
    let text = py::strip(&text);
    if py::len(text) < search.min_chars {
        return Err("insufficient-article-prose");
    }
    let published_at = py::str_or_empty(&document["published_date"]);
    let (Some(published), Some(current)) = (
        publication_day(app, &published_at, search.timezone).await,
        iso_date(py::head(search.today, 10)),
    ) else {
        return Err("unverified-publication-date-or-timezone");
    };
    let published_date = published.to_string();
    if let Some(bounds) = requested {
        let bound = |key: &str| bounds[key].as_str().unwrap_or("");
        if !(bound("start_date")..=bound("end_date")).contains(&&*published_date) {
            return Err("outside-requested-publication-window");
        }
    } else {
        let days = match search.time_range {
            "day" => 0,
            "week" => 7,
            "month" => 31,
            "year" => 366,
            _ => return Err("unverified-time-window"),
        };
        if !(0..=days).contains(&(current - published).num_days()) {
            return Err("outside-publication-window");
        }
    }
    if published > current {
        return Err("future-publication-date");
    }
    let url = py::strip(&py::str_or_empty(&result["url"])).to_owned();
    if !url
        .split_once(':')
        .is_some_and(|(scheme, _)| ["http", "https"].contains(&&*scheme.to_ascii_lowercase()))
    {
        return Err("invalid-source-url");
    }
    let title = [&document["title"], &result["title"]]
        .into_iter()
        .find(|title| py::truthy(title))
        .map_or_else(|| url.clone(), py::str);
    let events = document["event_dates"].as_array().cloned();
    Ok(json!({
        "title": py::strip(&title),
        "url": url,
        "published_date": published_date,
        "published_at": published_at,
        "publication_timezone": search.timezone,
        "fetched_at": py::str_or_empty(&document["fetched_at"]),
        "modified_date": py::str_or_empty(&document["modified_date"]),
        "event_dates": events.unwrap_or_default(),
        "excerpt": py::head(text, search.block_chars),
        "evidence_kind": "dated-article-excerpt",
    }))
}

/// `text` so that Markdown shows it as it is.
fn literal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            '`' => out.push_str(r"\\`"),
            '\\' | '*' | '_' | '{' | '}' | '[' | ']' => out.extend(['\\', c]),
            c => out.push(c),
        }
    }
    out
}

/// The records quoted word for word, with nothing added from a model.
fn news_evidence_answer(records: &[Value], window: &NewsWindow) -> String {
    let scope = if !window.error.is_empty() {
        format!(
            " {} No default search period was substituted.",
            window.error
        )
    } else if let Some(bounds) = &window.requested {
        let zone = py::str_or_empty(&bounds["timezone"]);
        format!(
            " Interpreted publication-date interval: {} through {} ({}).",
            py::str(&bounds["start_date"]),
            py::str(&bounds["end_date"]),
            if zone.is_empty() {
                "local timezone"
            } else {
                &zone
            }
        )
    } else if !window.time_range.is_empty() {
        format!(
            " No explicit date interval was specified; the search used the configured {} period.",
            window.time_range
        )
    } else {
        String::new()
    };
    if records.is_empty() {
        return format!(
            "I couldn't verify substantive, dated article evidence for this news request. The retrieved results \
             are insufficient for a factual news summary.{scope}"
        );
    }
    let mut out = String::from("Dated source excerpts (publication dates shown):");
    for record in records {
        let text = |key: &str| py::str(&record[key]);
        out.push_str(&format!(
            "\n\n- [{}]({}) — published {}.\n  > {}",
            literal(&text("title"))
                .replace('(', r"\(")
                .replace(')', r"\)"),
            text("url").replace('(', "%28").replace(')', "%29"),
            text("published_date"),
            literal(&text("excerpt")).replace('\n', "\n  > ")
        ));
    }
    out.push_str(
        "\n\nPublication dates describe the reports; they do not establish when the quoted events occurred.",
    );
    out + &scope
}

/// Grounding text made only of dated article excerpts. Records the accepted sources for the turn and adds
/// `_news_*`, `_web_stats` and `_web_sources` to `refined`.
pub fn news_research_evidence<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    refined: &'a mut Value,
    tools: &'a dyn NewsRetrieval,
    search: NewsSearch<'a>,
    emit: Option<Emit<'a>>,
) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let mut window = news_search_window(
            query,
            refined,
            search.today,
            search.timezone,
            search.time_range,
        );
        let found = if window.error.is_empty() {
            tools
                .search(&window.query, search.news_category, &window.time_range)
                .await
        } else {
            Vec::new()
        };
        let zone = window
            .requested
            .as_ref()
            .and_then(|bounds| bounds["timezone"].as_str())
            .filter(|zone| !zone.is_empty())
            .map(str::to_owned);
        let search = NewsSearch {
            time_range: &window.time_range,
            timezone: zone.as_deref().unwrap_or(search.timezone),
            ..search
        };

        let url_of = |result: &Value| py::str_or_empty(&result["url"]);
        let mut pending = found;
        pending.retain(|result| py::truthy(&result["url"]));
        let mut seen = HashSet::new();
        let mut records = Vec::new();
        let mut rejected = Map::new();
        let mut links_left = search.crawl_max;
        for _ in 0..search.passes.max(1) {
            let batch: Vec<Value> = pending
                .iter()
                .filter(|result| !seen.contains(&url_of(result)))
                .take(search.fetch_n.max(1))
                .cloned()
                .collect();
            if batch.is_empty() {
                break;
            }
            pending.retain(|result| !batch.contains(result));
            let urls: Vec<String> = batch.iter().map(url_of).collect();
            seen.extend(urls.iter().cloned());
            if let Some(emit) = emit {
                emit(json!({
                    "label": "checking dated article evidence",
                    "detail": format!("{} sources", batch.len()),
                }));
            }
            let pages =
                futures_util::future::join_all(urls.iter().map(|url| tools.fetch(url))).await;
            for ((result, url), page) in batch.iter().zip(&urls).zip(pages) {
                let document = tools.document(url).unwrap_or_default();
                let requested = window.requested.as_ref();
                match news_article_evidence(app, result, &document, &search, requested).await {
                    Ok(record) => {
                        records.push(record);
                        continue;
                    }
                    Err(reason) => {
                        let count = rejected.get(reason).and_then(Value::as_u64).unwrap_or(0);
                        rejected.insert(reason.into(), json!(count + 1));
                    }
                }
                if links_left == 0 {
                    continue;
                }
                let ranked = tools.rank_links(&page.links, &page.text, url);
                for link in ranked.into_iter().take(links_left) {
                    if !seen.contains(&link) && !pending.iter().any(|r| url_of(r) == link) {
                        pending.push(json!({"url": link, "title": ""}));
                        links_left -= 1;
                    }
                }
            }
            if records.len() >= search.fetch_n {
                break;
            }
        }
        records.truncate(search.fetch_n);

        let answer = news_evidence_answer(&records, &window);
        let sources: Vec<String> = (1..)
            .zip(&records)
            .map(|(n, record)| {
                let text = |key: &str| py::str(&record[key]);
                format!(
                    "[{n}] {} ({})\nPublished: {}\nEvent dates are separate: {}\n{}",
                    text("title"),
                    text("url"),
                    text("published_date"),
                    text("event_dates"),
                    text("excerpt")
                )
            })
            .collect();
        let sources = sources.join("\n\n");
        let refused: u64 = rejected.values().filter_map(Value::as_u64).sum();
        let stats = json!({"sources": records.len(), "real": records.len(),
                           "examined": seen.len(), "rejected": refused});
        let records = Value::Array(records);
        web_research::src_record(app, &records);
        let grounding = format!(
            "DATED SOURCE EVIDENCE. Cite only these article excerpts. Publication, update, retrieval and event \
             dates are distinct. Do not add current facts from model memory, infer that an event occurred today, \
             or turn an index/loading page into a story.\n\n{}",
            if sources.is_empty() { &answer } else { &sources }
        );
        if let Some(refined) = refined.as_object_mut() {
            refined.extend(
                [
                    ("_news_window", json!(window.requested.take())),
                    ("_news_search_time_range", json!(window.time_range)),
                    ("_news_evidence", records),
                    ("_news_answer", json!(answer)),
                    ("_news_evidence_rejected", Value::Object(rejected)),
                    ("_web_stats", stats),
                    ("_web_sources", json!(sources)),
                ]
                .map(|(key, value)| (key.to_owned(), value)),
            );
        }
        grounding
    })
}

/// The chat response to a news question: source excerpts, or a statement that there is no evidence.
#[allow(clippy::too_many_arguments)]
pub fn respond_news_evidence<'a>(
    app: &'a Arc<App>,
    refined: &'a mut Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
    query: &'a str,
    time_range: Option<&'a str>,
    emit: Option<Emit<'a>>,
) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        // What an earlier turn found must not pass for this one's evidence.
        if let Some(refined) = refined.as_object_mut() {
            for key in [
                "_news_evidence",
                "_news_answer",
                "_web_sources",
                "_news_time_range",
            ] {
                refined.shift_remove(key);
            }
            if let Some(range) = time_range.filter(|range| !range.is_empty()) {
                refined.insert("_news_time_range".into(), json!(range));
            }
        }
        web_research::web_research_enrich(app, query, Some(&mut *refined), emit, false).await;
        news_response(refined, streaming, chat_id, model)
    })
}

fn news_response(refined: &Value, streaming: bool, chat_id: &str, model: &str) -> Response {
    let records = refined["_news_evidence"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut answer = py::str_or_empty(&refined["_news_answer"]);
    if answer.is_empty() {
        let nothing = NewsWindow {
            query: String::new(),
            time_range: String::new(),
            requested: None,
            error: String::new(),
        };
        answer = news_evidence_answer(&[], &nothing);
    }
    if streaming {
        let (chat_id, model) = (chat_id.to_owned(), model.to_owned());
        let chunks = ctx::stream(|out| async move {
            for chunk in [
                Chunk {
                    content: Some(""),
                    role: Some("assistant"),
                    ..Chunk::default()
                },
                Chunk {
                    content: Some(&answer),
                    ..Chunk::default()
                },
                Chunk {
                    content: Some(""),
                    finish_reason: Some("stop"),
                    ..Chunk::default()
                },
            ] {
                out.send(sse::sse_chunk(chunk, &chat_id, &model)).await;
            }
            out.send(sse::sse_done()).await;
        });
        return sse::sse_response(chunks.map(Ok).boxed());
    }
    let refs: Vec<web_research::SourceRef> = records
        .iter()
        .map(|record| (py::str(&record["title"]), py::str(&record["url"])))
        .collect();
    axum::Json(json!({
        "id": chat_id, "object": "chat.completion", "created": py::now() as i64, "model": model,
        "choices": [{"index": 0, "message": {
            "role": "assistant", "content": answer,
            "annotations": web_research::sources_annotations(&refs, &answer),
        }, "finish_reason": "stop"}],
        "mios_sources": web_research::sources_metadata(&refs),
        "mios_news_evidence": records,
        "mios_news_window": refined["_news_window"],
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::State, Router};
    use std::sync::Mutex;

    #[test]
    fn sentences_with_only_ungrounded_figures_go() {
        let app = App::for_test("", &[]);
        let strip = |answer: &str, hay: &str| strip_ungrounded_figures(&app, answer, hay);
        assert_eq!(
            strip(
                "Deals as low as $184 are available. Prices drop to $999 today.",
                "We found fares around $184 on the route."
            ),
            "Deals as low as $184 are available."
        );
        assert_eq!(
            strip(
                "東京の価格は $184 です。大阪の価格は $999 です。",
                "東京 fares around $184 were found."
            ),
            "東京の価格は $184 です。"
        );
        assert_eq!(
            strip(
                "Up 5%. Down 7.5 %. Flat.\n\n\nCosts US$ 1,200.50 now! Was $77?\n\n\n\nEnd",
                "rose 15% then 5 percent, 7 items, 1,200 paid"
            ),
            "Up 5%. Down 7.5 %. Flat.\n\nCosts US$ 1,200.50 now!\n\nEnd"
        );
        for (answer, hay) in [
            ("It costs $500 and is 12% off.", "no numbers here"),
            ("", "x $5"),
            ("A $9. B $8. C $1.", "1"),
        ] {
            assert_eq!(strip(answer, hay), answer);
        }
    }

    #[test]
    fn configured_abbreviations_do_not_end_a_sentence() {
        let strip = |toml: &str| {
            strip_ungrounded_figures(
                &App::for_test(toml, &[]),
                "Items etc. $999 listed. Final price $184 today.",
                "Final price was $184.",
            )
        };
        assert_eq!(strip(""), "Final price $184 today.");
        assert_eq!(
            strip("[verity]\nsentence_abbreviations = [\"zzz.\"]"),
            "Items etc. Final price $184 today."
        );
    }

    fn article(published: &str) -> Value {
        json!({"document_type": "article", "article_text": "word ".repeat(20), "published_date": published,
               "title": "A (b) [c]_d", "event_dates": ["2026-10-10"], "fetched_at": "2026-11-03T03:00:00Z"})
    }

    fn day<'a>(today: &'a str, timezone: &'a str, time_range: &'a str) -> NewsSearch<'a> {
        NewsSearch {
            today,
            time_range,
            timezone,
            news_category: true,
            fetch_n: 2,
            passes: 2,
            crawl_max: 1,
            min_chars: 50,
            block_chars: 12,
        }
    }

    #[tokio::test]
    async fn only_dated_articles_of_the_readers_day_are_evidence() {
        let app = App::for_test("", &[]);
        let result = json!({"url": "https://e.invalid/a(1)", "title": "T"});
        let new_york = day("2026-11-02", "America/New_York", "day");
        let check = |document: Value, search: NewsSearch<'static>, window: Option<Value>| {
            let (app, result) = (app.clone(), result.clone());
            async move {
                news_article_evidence(&app, &result, &document, &search, window.as_ref()).await
            }
        };
        assert_eq!(
            check(article("2026-11-03T00:15:00Z"), new_york.clone(), None).await,
            Ok(
                json!({"title": "A (b) [c]_d", "url": "https://e.invalid/a(1)",
                "published_date": "2026-11-02", "published_at": "2026-11-03T00:15:00Z",
                "publication_timezone": "America/New_York", "fetched_at": "2026-11-03T03:00:00Z",
                "modified_date": "", "event_dates": ["2026-10-10"], "excerpt": "word word wo",
                "evidence_kind": "dated-article-excerpt"})
            )
        );
        let undated = "unverified-publication-date-or-timezone";
        for (published, search, expect) in [
            ("2026-11-03", new_york.clone(), "outside-publication-window"),
            (
                "2026-11-03T00:15:00Z",
                day("2026-11-02", "Nowhere/Else", "day"),
                undated,
            ),
            (
                "2026-11-03T00:15:00Z",
                day("2026-11-02", "../UTC", "day"),
                undated,
            ),
            (
                "2026-11-03T00:15:00",
                day("2026-11-03", "America/New_York", "day"),
                "2026-11-03",
            ),
            (
                "2026-11-02 23:30-0500",
                day("2026-11-03", "Asia/Tokyo", "day"),
                "2026-11-03",
            ),
            ("2026-11-02T2330+09", new_york.clone(), "2026-11-02"),
            ("2026-11-02T10Z", new_york.clone(), "2026-11-02"),
            ("20261102", new_york.clone(), "2026-11-02"),
            ("2026-W45-1", new_york.clone(), "2026-11-02"),
            ("2026W451", new_york.clone(), "2026-11-02"),
            ("2026W45", new_york.clone(), "2026-11-02"),
            ("2026-W45-1T09:00", new_york.clone(), "2026-11-02"),
            ("2026-W45-8", new_york.clone(), undated),
            ("2026-W54-1", new_york.clone(), undated),
            ("2026-W45T09", new_york.clone(), undated),
            ("20261302", new_york.clone(), undated),
            ("20261102Z", new_york.clone(), undated),
            ("20261103T001500Z", new_york.clone(), "2026-11-02"),
            ("2026-11-02Z", new_york.clone(), "2026-11-02"),
            ("2026-11-03 00:15:00 +0000", new_york.clone(), "2026-11-02"),
            (
                "2026-11-02T00:15:00.123456+00:00",
                new_york.clone(),
                "outside-publication-window",
            ),
            ("2026-11-02Tnoon", new_york.clone(), undated),
            ("2026-11-02T25:00Z", new_york.clone(), undated),
            ("2026-11-02T00:1500Z", new_york.clone(), undated),
            ("2026-11-02T", new_york.clone(), undated),
            ("+2026-1-02", new_york.clone(), undated),
            ("", new_york.clone(), undated),
            ("2026-10-20", day("2026-11-02", "", "month"), "2026-10-20"),
            (
                "2026-10-20",
                day("2026-11-02", "", ""),
                "unverified-time-window",
            ),
        ] {
            let got = match check(article(published), search, None).await {
                Ok(record) => py::str(&record["published_date"]),
                Err(reason) => reason.into(),
            };
            assert_eq!(got, expect, "{published}");
        }
        let window =
            json!({"start_date": "2026-10-01", "end_date": "2026-10-05", "timezone": null});
        assert!(check(
            article("2026-10-05"),
            new_york.clone(),
            Some(window.clone())
        )
        .await
        .is_ok());
        assert_eq!(
            check(article("2026-10-06"), new_york, Some(window)).await,
            Err("outside-requested-publication-window")
        );
    }

    fn window(time_range: &str, requested: Option<Value>, error: &str) -> NewsWindow {
        NewsWindow {
            query: "rust".into(),
            time_range: time_range.into(),
            requested,
            error: error.into(),
        }
    }

    #[test]
    fn excerpts_are_quoted_literally_and_gaps_are_named() {
        let record = json!({"title": "A (b) [c]_d", "url": "https://e.invalid/a(1)",
            "published_date": "2026-11-02", "excerpt": "It's `x` & *y*\n\\z <b>"});
        assert_eq!(
            news_evidence_answer(&[record], &window("day", None, "")),
            "Dated source excerpts (publication dates shown):\n\n- [A \\(b\\) \\[c\\]\\_d](https://e.invalid/a%281%29) — published 2026-11-02.\n  > It&#x27;s \\\\`x\\\\` &amp; \\*y\\*\n  > \\\\z &lt;b&gt;\n\nPublication dates describe the reports; they do not establish when the quoted events occurred. No explicit date interval was specified; the search used the configured day period."
        );
        let bounds =
            json!({"start_date": "2026-10-01", "end_date": "2026-10-05", "timezone": null});
        assert!(news_evidence_answer(&[], &window("", Some(bounds), "")).ends_with(
            "news summary. Interpreted publication-date interval: 2026-10-01 through 2026-10-05 (local timezone)."
        ));
        assert!(news_evidence_answer(&[], &window("", None, "Bad."))
            .ends_with("news summary. Bad. No default search period was substituted."));
    }

    #[test]
    fn a_named_interval_replaces_the_default_search_period() {
        let look = |query: &str, refined: Value| {
            let w = news_search_window(query, &refined, "2026-11-03", "UTC", "month");
            (w.query, w.time_range, w.requested.is_some(), w.error)
        };
        let named = |start: &str, end: &str| json!({"requested_time_window": {"start_date": start, "end_date": end, "timezone": null}});
        let expect = |query: &str, range: &str, requested: bool, error: &str| {
            (
                query.to_owned(),
                range.to_owned(),
                requested,
                error.to_owned(),
            )
        };
        assert_eq!(
            look("rust", json!({"_requested_time_window_error": "E"})),
            expect("rust", "", false, "E")
        );
        assert_eq!(
            look("rust", json!({})),
            expect("rust 2026", "month", false, "")
        );
        assert_eq!(
            look("rust 2025", json!({})),
            expect("rust 2025", "month", false, "")
        );
        assert_eq!(
            look("rust", named("2026-11-03", "2026-11-03")),
            expect("rust 2026-11-03", "day", true, "")
        );
        assert_eq!(
            look("rust", named("2026-10-02", "2026-11-03")),
            expect("rust 2026-10-02 2026-11-03", "year", true, "")
        );
        assert_eq!(
            look("rust", named("2026-10-01", "2026-10-05")),
            expect("rust 2026-10-01 2026-10-05", "", true, "")
        );
    }

    struct Shelf;
    impl NewsRetrieval for Shelf {
        fn search<'a>(
            &'a self,
            query: &'a str,
            news: bool,
            range: &'a str,
        ) -> BoxFuture<'a, Vec<Value>> {
            assert_eq!((query, news, range), ("rust 2026", true, "day"));
            Box::pin(async {
                vec![
                    json!({"url": "https://e.invalid/index"}),
                    json!({"title": "no address"}),
                    json!({"url": "https://e.invalid/old"}),
                ]
            })
        }
        fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Fetched> {
            Box::pin(async move {
                Fetched {
                    text: url.into(),
                    ..Fetched::default()
                }
            })
        }
        fn document(&self, url: &str) -> Option<Value> {
            match url.rsplit('/').next()? {
                "old" => Some(article("2024-01-02")),
                "story" => Some(article("2026-11-02")),
                _ => None,
            }
        }
        fn rank_links(&self, _: &[Value], text: &str, page_url: &str) -> Vec<String> {
            assert_eq!(text, page_url);
            ["old", "story", "more"]
                .map(|name| format!("https://e.invalid/{name}"))
                .into()
        }
    }

    #[tokio::test]
    async fn a_rejected_page_leads_to_the_dated_story_behind_it() {
        let app = App::for_test("", &[]);
        let mut refined = json!({"news": true});
        let mut search = day("2026-11-02", "", "day");
        // Among the two best links of the index one is already read, so one is followed.
        search.crawl_max = 2;
        let steps = Mutex::new(Vec::new());
        let emit = |step: Value| steps.lock().unwrap().push(step["detail"].clone());
        let text =
            news_research_evidence(&app, "rust", &mut refined, &Shelf, search, Some(&emit)).await;
        assert!(text.starts_with("DATED SOURCE EVIDENCE."));
        assert!(text.ends_with(
            "into a story.\n\n[1] A (b) [c]_d (https://e.invalid/story)\nPublished: 2026-11-02\n\
             Event dates are separate: ['2026-10-10']\nword word wo"
        ));
        assert_eq!(*steps.lock().unwrap(), ["2 sources", "1 sources"]);
        assert_eq!(
            refined["_news_evidence_rejected"],
            json!({"not-article": 1, "outside-publication-window": 1})
        );
        assert_eq!(
            refined["_web_stats"],
            json!({"sources": 1, "real": 1, "examined": 3, "rejected": 2})
        );
        let response = news_response(&refined, false, "c1", "m");
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["choices"][0]["message"]["content"],
            refined["_news_answer"]
        );
        assert_eq!(body["mios_sources"][0]["url"], "https://e.invalid/story");
        assert_eq!(body["mios_news_window"], Value::Null);
        let stream = news_response(&json!({}), true, "c1", "m").into_body();
        let text = axum::body::to_bytes(stream, 1 << 20).await.unwrap();
        let text = String::from_utf8(text.into()).unwrap();
        assert!(text.contains("couldn't verify") && text.ends_with("data: [DONE]\n\n"));
    }

    type Asked = Arc<Mutex<Vec<Value>>>;

    /// A model that answers with `replies` in turn, then never again.
    async fn model(replies: Vec<Value>) -> (String, Asked) {
        let asked = Asked::default();
        let state = (Arc::new(Mutex::new(replies.into_iter())), asked.clone());
        type Held = (Arc<Mutex<std::vec::IntoIter<Value>>>, Asked);
        let app = Router::new()
            .fallback(
                |State((replies, asked)): State<Held>, body: String| async move {
                    asked
                        .lock()
                        .unwrap()
                        .push(serde_json::from_str(&body).unwrap());
                    let next = replies.lock().unwrap().next();
                    match next {
                        Some(reply) => axum::Json(reply),
                        None => std::future::pending().await,
                    }
                },
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (url, asked)
    }

    fn says(content: &str) -> Value {
        json!({"model": "served", "choices": [{"index": 0, "message": {"role": "assistant", "content": content},
               "finish_reason": "stop"}]})
    }

    const TOOL_TEXT: &str = r#"<tool_call>{"name":"read","arguments":{}}</tool_call>"#;

    fn polishing(url: &str, more: &[(&str, &str)]) -> Arc<App> {
        let mut env = vec![
            ("MIOS_POLISH_ENDPOINT", url),
            ("MIOS_POLISH_MODEL", "chosen"),
            ("MIOS_REFINE_ENDPOINT", url),
            ("MIOS_REFINE_MODEL", "chosen"),
            ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", url),
            ("MIOS_POLISH_TIMEOUT_SECONDS", "1"),
        ];
        env.extend(more);
        App::for_test(
            "[ports]\nagent_pipe = 1\nhermes = 2\nllm_light = 3\nllm_heavy = 6\npgvector = 4\nsearxng = 5\n",
            &env,
        )
    }

    #[tokio::test]
    async fn recovery_keeps_the_evidence_and_refuses_another_tool_request() {
        let mut cut = says("half");
        cut["choices"][0]["finish_reason"] = json!("length");
        let (url, asked) = model(vec![
            says(" The answer. "),
            says(TOOL_TEXT),
            cut,
            json!({"choices": []}),
        ])
        .await;
        let app = polishing(&url, &[]);
        let messages = json!([{"role": "user", "content": "q"}, {"role": "system", "content": "RULES"},
                              {"role": "tool", "content": "found"}]);
        let recover =
            || recover_final_answer(&app, &url, "chosen", &[], &messages, TOOL_TEXT, Some(8));
        assert_eq!(recover().await, "The answer.");
        let sent = asked.lock().unwrap()[0].clone();
        assert_eq!(
            (&sent["model"], &sent["max_tokens"]),
            (&json!("chosen"), &json!(8))
        );
        assert_eq!(
            sent["messages"][0]["content"],
            format!("RULES\n\n{POLISH_SYSTEM}")
        );
        assert_eq!(sent["messages"][2]["content"], "found");
        assert_eq!(sent["messages"][3]["content"], TOOL_TEXT);
        assert_eq!(sent["messages"][4]["role"], "user");
        for _ in 0..3 {
            assert_eq!(recover().await, "");
        }
        // The model hangs now: the time limit ends the wait.
        assert_eq!(recover().await, "");
        assert_eq!(asked.lock().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn polish_checks_the_draft_and_drops_what_nothing_supports() {
        use std::os::unix::fs::PermissionsExt;
        let bin = tempfile::tempdir().unwrap();
        let tool = bin.path().join("mios-web-search");
        std::fs::write(
            &tool,
            "#!/bin/sh\nprintf '{\"results\":[{\"title\":\"%s\",\"url\":\"u\",\"content\":\"costs $184\"}]}' \"$5\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:/usr/bin:/bin", bin.path().display());
        let (url, asked) = model(vec![
            says("<think>x</think>{\"queries\": [\"fare price\", \" \", \"b\", \"c\"]}"),
            says("Costs $184. Or $999."),
            says("Which one do you mean?"),
            says("{\"question\": \"Which day?\"}"),
            says("{\"queries\": {\"fare price\": 1, \" \": 2}}"),
            says("Costs $184."),
            says("{}"),
        ])
        .await;
        let skills = tempfile::tempdir().unwrap();
        let env = [
            ("PATH", path.as_str()),
            ("MIOS_ASK_CLARIFY_JUDGE", "true"),
            ("MIOS_SKILLS_EPISODIC_DIR", skills.path().to_str().unwrap()),
        ];
        let app = polishing(&url, &env);
        let mut refined = json!({"intended_outcome": "a price", "hint_tools": ["Web_Search "]});
        let options = PolishOptions {
            original_user_text: " fare? ",
            persona_system: "brief",
            agent_tools: Some(&[]),
            ..PolishOptions::default()
        };
        let answer = polish_response(&app, "draft", Some(&mut refined), options.clone())
            .await
            .unwrap();
        assert_eq!(answer.as_deref(), Some("Costs $184."));
        assert_eq!(refined["_verity_steps"].as_array().unwrap().len(), 2);
        let prompt = py::str(&asked.lock().unwrap()[1]["messages"][1]["content"]);
        assert!(prompt.starts_with(
            "User's ORIGINAL message (reply in THIS exact language, one language only):\nfare?\n\n\
             Tools the agent ACTUALLY invoked this turn: (none)\n\nLIVE FACT-CHECK"
        ));
        assert!(prompt.ends_with(
            "CHECK: fare price\n  - fare price (u) costs $184\n\nCHECK: b\n  - b (u) costs $184\n\n\
             Raw answer from sub-agent:\ndraft"
        ));
        let mut refined = json!({"intended_outcome": "a price"});
        let answer = polish_response(&app, "draft", Some(&mut refined), options.clone())
            .await
            .unwrap();
        assert_eq!(
            answer.as_deref(),
            Some("Which one do you mean?\n\n```json\n{\"mios_clarification\": {\"question\": \"Which day?\"}}\n```")
        );
        // Queries given as an object: its names are searched.
        let mut refined = json!({"intended_outcome": "a price", "hint_tools": ["web_search"]});
        let answer = polish_response(&app, "draft", Some(&mut refined), options)
            .await
            .unwrap();
        assert_eq!(answer.as_deref(), Some("Costs $184."));
        assert_eq!(refined["_verity_steps"][0]["detail"], "fare price");
        assert_eq!(refined["_verity_steps"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn polish_is_skipped_for_short_drafts_and_checked_news() {
        let (url, asked) = model(vec![]).await;
        let app = polishing(&url, &[]);
        let run = |raw: &'static str, mut refined: Value| {
            let app = app.clone();
            async move {
                let options = PolishOptions::default();
                polish_response(&app, raw, Some(&mut refined), options)
                    .await
                    .unwrap()
            }
        };
        let news = json!({"news": true, "_news_answer": "checked"});
        assert_eq!(run("invented", news).await.as_deref(), Some("checked"));
        assert_eq!(run(" ", json!({"intended_outcome": "x"})).await, None);
        assert_eq!(run("short", json!({})).await, None);
        assert!(asked.lock().unwrap().is_empty());
        let off = polishing(&url, &[("MIOS_POLISH_ENABLE", "false")]);
        let mut refined = json!({"intended_outcome": "x"});
        assert_eq!(
            polish_response(&off, "raw", Some(&mut refined), PolishOptions::default()).await,
            Ok(None)
        );
    }

    #[test]
    fn a_list_that_is_none_is_walked_as_python_does() {
        assert_eq!(listed(&json!([1.5, null, "a b"])), ["1.5", "None", "a b"]);
        assert_eq!(listed(&json!({"web_search": 1})), ["web_search"]);
        assert_eq!(listed(&json!("fé ")), ["f", "é", " "]);
        assert!(listed(&json!(true)).is_empty());
    }

    #[tokio::test]
    async fn a_limit_that_is_no_number_is_an_error() {
        let (url, asked) = model(vec![says("Short."), says("Short."), says("Short.")]).await;
        let app = polishing(&url, &[]);
        for (limit, sent) in [
            (json!("abc"), None),
            (json!([1]), None),
            (json!("77"), Some(77)),
            (json!(7.9), Some(7)),
            (json!([]), Some(800)),
        ] {
            let before = asked.lock().unwrap().len();
            let options = PolishOptions {
                max_tokens: Some(&limit),
                ..PolishOptions::default()
            };
            let mut refined = json!({"intended_outcome": "x"});
            let answer = polish_response(&app, "raw", Some(&mut refined), options).await;
            let expect = sent.map(|_| Some("Short.".to_owned()));
            assert_eq!(answer.ok(), expect, "{limit}");
            let asked = asked.lock().unwrap();
            let got = asked.get(before).map(|payload| &payload["max_tokens"]);
            assert_eq!(got, sent.map(|n| json!(n)).as_ref());
        }
    }

    #[tokio::test]
    async fn a_reply_that_is_not_text_is_no_answer() {
        let parts = |content: Value| json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]});
        let (url, asked) = model(vec![
            parts(json!([{"type": "text", "text": "a list"}])),
            parts(json!(42)),
            parts(json!({"queries": ["never searched"]})),
            says("Done."),
        ])
        .await;
        let app = polishing(&url, &[]);
        for hints in [json!([]), json!([]), json!(["web_search"])] {
            let mut refined = json!({"intended_outcome": "x", "hint_tools": hints});
            let options = PolishOptions::default();
            let answer = polish_response(&app, "raw", Some(&mut refined), options)
                .await
                .unwrap();
            let expect = (hints != json!([])).then_some("Done.");
            assert_eq!(answer.as_deref(), expect);
            assert_eq!(refined.get("_verity_steps"), None);
        }
        assert_eq!(asked.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn a_streamed_polish_reports_its_end_and_a_stuck_reader_does_not_hold_it() {
        let (url, _) = model(vec![says("Done."), says(TOOL_TEXT)]).await;
        let app = polishing(&url, &[]);
        let events = Arc::new(Mutex::new(Vec::new()));
        let seen = events.clone();
        let sink: EventSink = Arc::new(move |event| {
            seen.lock().unwrap().push(event);
            Box::pin(async {})
        });
        let mut refined = json!({"intended_outcome": "x"});
        let mut run = async |sink: EventSink| {
            let options = PolishOptions {
                on_delta: Some(sink),
                ..PolishOptions::default()
            };
            polish_response(&app, "raw", Some(&mut refined), options)
                .await
                .unwrap()
        };
        assert_eq!(run(sink.clone()).await.as_deref(), Some("Done."));
        let done = events.lock().unwrap().last().cloned();
        assert_eq!(
            done,
            Some(
                json!({"kind": "done", "model": "served", "lane": "polish", "finish_reason": "stop"})
            )
        );
        assert_eq!(run(sink).await, None);
        assert_eq!(
            events.lock().unwrap().last().unwrap()["error"],
            "unfinished_synthesis"
        );
        let stuck: EventSink = Arc::new(|_| Box::pin(std::future::pending()));
        assert_eq!(run(stuck).await, None);
    }

    #[test]
    fn a_held_action_is_offered_once() {
        let mut answer = "Later. \n".to_owned();
        let proposal = Proposal {
            tool: "wipe".into(),
            args: json!({"é": 1}),
            action_hash: "h".into(),
        };
        add_proposal(&mut answer, &proposal);
        assert!(answer.starts_with(
            "Later.\n\n> 🛠️ **Proposed action — needs your OK.** I can run `wipe` for you, but"
        ));
        assert!(answer.ends_with(
            "until then.)\n\n```json\n{\"mios_proposed_action\": {\"tool\": \"wipe\", \"args\": {\"é\": 1}, \
             \"action_hash\": \"h\", \"reply_yes_to_run\": true}}\n```"
        ));
        let once = answer.clone();
        add_proposal(&mut answer, &proposal);
        assert_eq!(answer, once);
    }
}
