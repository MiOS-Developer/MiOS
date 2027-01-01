// AI-hint: What a single-agent turn looks up before the model answers: recalled memory, this machine's state, a web search, a calculation and a file by name.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py, src/mios-rs/mios-agent-pipe/src/dispatch/mod.rs, src/mios-rs/mios-agent-pipe/src/routing/web_research.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use super::{model_post, pattern, prompt, prompt::note, Lane, NativeTurn, Plan};
use crate::server::settings::Settings;
use crate::{
    access::policy::needs_approval,
    app::App,
    context::grounding::current_date_str,
    ctx,
    dispatch::dispatch_mios_verb,
    http, info,
    kernel::config::{toml_section, Config},
    memory::knowledge::{recall_agent_memory, recall_knowledge},
    py,
    routing::{
        jsonsalvage::loads_lenient,
        lanes_resolver::{inference_headers, pick_inference_backend},
        toolexec::Push,
        verbcatalog::VerbCatalog,
        web_research::{anchor_tokens, src_record, web_research_enrich, SourceRef},
    },
    server::enrich::{needs_compute, rag_enrich, read_tool_enrich},
};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

/// What the look-ups of a turn found, apart from the messages they add.
#[derive(Default)]
pub(super) struct Found {
    /// Text of this machine's state, "" when none was read.
    pub local: String,
    /// All text that came from the web: the answer is checked against it.
    pub web: String,
    pub sources: Vec<SourceRef>,
    /// Whole pages were read, not only search results.
    pub pages: bool,
    /// A processor lane can answer a file question from the paths found.
    pub files: bool,
}

fn first<'a>(row: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter()
        .map(|key| &row[*key])
        .find(|value| py::truthy(value))
        .unwrap_or(&Value::Null)
}

/// A tool's text: the first of `keys` that says something, else the whole result as Python prints it.
fn result_text(result: &Value, keys: &[&str]) -> String {
    let said = first(result, keys);
    py::str(if said.is_null() { result } else { said })
}

/// Saved facts, earlier answers and stored documents that match the question. A small lane (`light`) gets only the
/// facts, and only on the first question.
pub(super) async fn recall(
    app: &Arc<App>,
    question: &str,
    light: bool,
    first_question: bool,
) -> String {
    let parts = if !light {
        let (facts, answers, documents) = futures_util::future::join3(
            ctx::scope(recall_agent_memory(app, question)),
            ctx::scope(recall_knowledge(app, question)),
            ctx::scope(rag_enrich(app, question)),
        )
        .await;
        vec![facts, answers, documents]
    } else if first_question {
        vec![recall_agent_memory(app, question).await]
    } else {
        Vec::new()
    };
    let parts: Vec<String> = parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect();
    parts.join("\n\n")
}

/// Run the local read tools when the plan asks about this machine.
pub(super) async fn local_state(
    app: &Arc<App>,
    turn: &NativeTurn,
    plan: &mut Plan,
    lane: &Lane,
    push: Push<'_>,
    messages: &mut Vec<Value>,
    found: &mut Found,
) {
    if !plan.on("local_state") {
        return;
    }
    let text = read_tool_enrich(app, plan.0.as_mut(), turn.session_id.as_deref()).await;
    if !text.trim().is_empty() {
        push(" 🖥️");
        messages.push(note(py::head(
            &text,
            if lane.compact { 1000 } else { 6000 },
        )));
    }
    found.local = text;
}

/// Search the web when the plan asks for it, and put what was found in front of the model.
pub(super) async fn web(
    app: &Arc<App>,
    turn: &NativeTurn,
    plan: &mut Plan,
    lane: &Lane,
    push: Push<'_>,
    messages: &mut Vec<Value>,
    found: &mut Found,
) {
    if !plan.on("web") && !plan.on("news") {
        return;
    }
    let question = turn.last_user_text.as_str();
    let no_location = plan.on("_missing_location");
    let rewrite =
        app.part::<Settings>().native_loop_query_reformulate && !plan.on("_deterministic");
    let query = if rewrite || !found.local.trim().is_empty() || no_location {
        web_query(app, question, &found.local, no_location).await
    } else {
        question.to_owned()
    };
    let query = clean_query(app, &query, question, no_location);
    if query.trim().is_empty() {
        return;
    }
    if plan.on("web") && !plan.on("news") {
        let text = web_research_enrich(app, &query, plan.0.as_mut(), None, true).await;
        if !text.trim().is_empty() {
            found.pages = true;
            push(" 🌐");
            found.web.push_str(&format!("\n{text}"));
            let (lead, room) = if lane.compact {
                (prompt::EVIDENCE_COMPACT, 950)
            } else {
                (prompt::EVIDENCE, 6000)
            };
            messages.push(note(format!("{lead}{}", py::head(&text, room))));
            return;
        }
    }
    let session = turn.session_id.as_deref();
    let Ok(result) = dispatch_mios_verb(app, "web_search", &json!({"query": query}), session).await
    else {
        return;
    };
    let text = result_text(&result, &["result", "output", "results"]);
    if text.trim().is_empty() {
        return;
    }
    push(" 🔎");
    found.web.push_str(&format!("\n{text}"));
    messages.push(note(format!(
        "{}{}",
        prompt::SEARCH_RESULTS,
        py::head(&text, 6000)
    )));
    let rows = loads_lenient(&text).map_or(Value::Null, |said| said["results"].clone());
    for row in rows.as_array().into_iter().flatten().take(6) {
        let said = |key: &str| py::strip(&py::str_or_empty(&row[key])).to_owned();
        if said("url").starts_with("http") {
            found.sources.push((said("title"), said("url")));
        }
    }
    if rows.is_array() {
        src_record(app, &rows);
    }
}

/// Work out a calculation in the sandbox when the question needs one. Never asks for an approval: nobody asked for
/// this step.
pub(super) async fn compute(
    app: &Arc<App>,
    turn: &NativeTurn,
    plan: &Plan,
    push: Push<'_>,
    messages: &mut Vec<Value>,
) {
    if !app.part::<Settings>().native_loop_math_hint
        || app.part::<VerbCatalog>().verbs.get("coderun").is_none()
        || needs_approval(app, "coderun", None)
    {
        return;
    }
    let question = turn.last_user_text.as_str();
    let needed = match plan.get("_needs_compute") {
        Value::Null if plan.on("_deterministic") || plan.on("web") => false,
        Value::Null => needs_compute(app, question).await,
        known => py::truthy(known),
    };
    if !needed {
        return;
    }
    let code = compute_snippet(app, question).await;
    if code.trim().is_empty() {
        return;
    }
    let args = json!({"code": code, "lang": "python"});
    let session = turn.session_id.as_deref();
    let Ok(result) = dispatch_mios_verb(app, "coderun", &args, session).await else {
        return;
    };
    let output = first(&result, &["output", "result", "stdout"]);
    let table = match output {
        Value::String(text) => loads_lenient(text),
        Value::Object(_) => Some(output.clone()),
        _ => None,
    };
    let text = match &table {
        Some(table) => py::str_or_empty(first(table, &["stdout", "output"])),
        None => py::str_or_empty(output),
    };
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    push(" 🧮");
    info!(
        "native-loop: compute prefetch -> {}",
        py::head(text, 80).replace('\n', " ")
    );
    messages.push(note(format!(
        "{}{}{}",
        prompt::COMPUTED,
        py::head(text, 600),
        prompt::COMPUTED_RULE
    )));
}

/// Look up the file the question names, when it was routed to the files domain.
pub(super) async fn files(
    app: &Arc<App>,
    turn: &NativeTurn,
    plan: &Plan,
    lane: &Lane,
    push: Push<'_>,
    messages: &mut Vec<Value>,
    found: &mut Found,
) {
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"['"]([^'"]+\.[A-Za-z0-9]{1,8})['"]"#));
    static BARE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b([\w.+-]+\.[A-Za-z0-9]{1,8})\b"));
    static MORE: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"(?i)\b(?:read|edit|modify|write|delete|create|open|cat|show\s+contents)\b")
    });
    let question = turn.last_user_text.as_str();
    let named = QUOTED
        .captures(question)
        .or_else(|| BARE.captures(question));
    let Some(name) = named.map(|named| named[1].trim().to_owned()) else {
        return;
    };
    let catalog = app.part::<VerbCatalog>();
    let mut hits = Vec::new();
    for verb in ["everything_search", "fs_search"] {
        if catalog.verbs.get(verb).is_none() {
            continue;
        }
        let session = turn.session_id.as_deref();
        let Ok(result) = dispatch_mios_verb(app, verb, &json!({"query": name}), session).await
        else {
            continue;
        };
        let text = result_text(&result, &["output", "result"]);
        let text = text.trim();
        if !["", "{}", "null", "[]", "\"\""].contains(&text) {
            let room = if lane.compact { 600 } else { 1500 };
            hits.push(format!("{verb} -> {}", py::head(text, room)));
        }
    }
    if hits.is_empty() {
        return;
    }
    found.files = lane.compact && plan.on("_cpu_fast") && !MORE.is_match(question);
    push(" 📁");
    messages.push(note(format!(
        "LIVE local file-search results for '{name}{}{}",
        prompt::FILES_RULE,
        hits.join("\n")
    )));
}

// ---- the small model that writes a query or a snippet ----------------------------------------

/// One short answer from the router model, or None when it cannot be had.
async fn ask_small(app: &Arc<App>, system: &str, text: &str, max_tokens: i64) -> Option<String> {
    let config = app.part::<Config>();
    let (endpoint, model) = pick_inference_backend(
        app,
        &config.planner_endpoint,
        &config.router_model,
        &["MIOS_AGENT_PIPE_PLANNER_ENDPOINT"],
        &["MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"],
        false,
    )
    .await
    .ok()?;
    let payload = json!({
        "model": model,
        "messages": [{"role": "system", "content": system}, {"role": "user", "content": text}],
        "chat_template_kwargs": {"enable_thinking": false},
        "temperature": 0.0, "max_tokens": max_tokens, "stream": false,
    });
    let headers = inference_headers(app, &endpoint);
    let url = format!("{endpoint}/chat/completions");
    let reply = model_post(
        app,
        http::post(url, &payload),
        &headers,
        config.planner_timeout_s as f64,
    )
    .await
    .ok()?;
    if reply.status != 200 {
        return None;
    }
    let body = reply.json().await.ok()?;
    let said = &body["choices"][0]["message"]["content"];
    Some(said.as_str().unwrap_or_default().trim().to_owned())
}

/// Python that prints the result the user asks for, or "" when there is nothing to work out.
async fn compute_snippet(app: &Arc<App>, question: &str) -> String {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"^```[A-Za-z0-9_]*\n?"));
    static CLOSE: LazyLock<Regex> = LazyLock::new(|| pattern(r"\n?```\s*$"));
    if question.trim().is_empty() {
        return String::new();
    }
    let said = ask_small(app, prompt::SNIPPET, py::head(question, 1000), 300).await;
    let said = said.unwrap_or_default();
    let code = OPEN.replace(&said, "");
    py::head(CLOSE.replace(&code, "").trim(), 2000).to_owned()
}

/// A web query for the question: names the parts the local tools found when it is about this machine. Without the
/// model it is the question, or "" when the location is unknown and must not be guessed.
async fn web_query(app: &Arc<App>, question: &str, local: &str, no_location: bool) -> String {
    if question.trim().is_empty() {
        return question.to_owned();
    }
    let rule = if no_location {
        prompt::QUERY_NO_LOCATION
    } else {
        ""
    };
    let asked = py::head(question, 500);
    let (system, text) = if local.trim().is_empty() {
        let today = current_date_str();
        let system = format!("{}{today}{}{rule}", prompt::QUERY_1, prompt::QUERY_2);
        (system, asked.to_owned())
    } else {
        let text = format!(
            "User question: {asked}\n\nThis machine's components (from local tools):\n{}",
            py::head(local, 1500)
        );
        (format!("{}{rule}", prompt::QUERY_LOCAL), text)
    };
    let said = ask_small(app, &system, &text, 60).await.unwrap_or_default();
    let query = clean_query(app, &said, question, no_location);
    if query.is_empty() && !no_location && !is_none(&said) {
        return question.to_owned();
    }
    query
}

fn is_none(text: &str) -> bool {
    ["NONE", "N/A", "NULL"].contains(&text.trim().to_uppercase().as_str())
}

fn is_refusal(text: &str) -> bool {
    static REFUSAL: LazyLock<Regex> = LazyLock::new(|| {
        pattern(concat!(
            r"(?i)\b(?:i(?:\s+am|['’]?m)\s+an?\s+ai|as\s+an\s+ai|",
            r"(?:do\s+not|don['’]?t)\s+(?:have\s+(?:real[- ]time|access|personal)|know)|",
            r"without\s+real[- ]time\s+(?:access|data|weather|info(?:rmation)?)|",
            r"(?:cannot|can['’]?t)\s+(?:access|provide|determine|see|check|know|answer|fetch|retrieve|view|read|inspect|verify)|",
            r"sorry[, ]+i\s+(?:cannot|can['’]?t|do\s+not|don['’]?t|am\s+unable)|",
            r"unable\s+to|here\s+is\s+(?:a|an)\s+overview)\b",
        ))
    });
    REFUSAL.is_match(text)
}

/// The query as search words. A refusal or a whole sentence becomes the question's own content words, without the
/// phrases that need a location when it is unknown.
fn clean_query(app: &Arc<App>, query: &str, question: &str, no_location: bool) -> String {
    static THOUGHT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?s)<think>.*?</think>"));
    let query = THOUGHT.replace_all(query, "");
    let query = query.trim().trim_matches('"').trim_matches('\'').trim();
    if query.is_empty() || is_none(query) {
        return String::new();
    }
    let prose =
        py::len(query) > 120 || query.contains('.') && query.split_whitespace().count() > 12;
    if !prose && !is_refusal(query) {
        return py::head(query, 200).to_owned();
    }
    let mut source = question.to_owned();
    if no_location {
        let routing = toml_section(app, "routing");
        let phrases = routing["location_sensitive_phrases"].as_array();
        let mut phrases: Vec<String> = phrases
            .into_iter()
            .flatten()
            .map(|phrase| py::str(phrase).trim().to_owned())
            .filter(|phrase| !phrase.is_empty())
            .collect();
        phrases.sort_by_key(|phrase| std::cmp::Reverse(py::len(phrase)));
        for phrase in phrases {
            source = without_phrase(&source, &phrase);
        }
    }
    keywords(&source, &anchor_tokens(app, &source))
}

/// `text` with a space for each `phrase` that is not part of a longer word.
fn without_phrase(text: &str, phrase: &str) -> String {
    let whole = format!(
        "(?i)(?<![a-z0-9]){}(?![a-z0-9])",
        fancy_regex::escape(phrase)
    );
    match fancy_regex::Regex::new(&whole) {
        Ok(whole) => whole.replace_all(text, " ").into_owned(),
        Err(_) => text.to_owned(),
    }
}

/// The first eight different words of `text` that are content words, singular or plural.
fn keywords(text: &str, content: &HashSet<String>) -> String {
    let text = text.to_lowercase();
    let mut words: Vec<&str> = Vec::new();
    for word in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        let singular = word.strip_suffix('s').filter(|_| word.len() >= 5);
        if (content.contains(word) || singular.is_some_and(|word| content.contains(word)))
            && !word.is_empty()
            && !words.contains(&word)
        {
            words.push(word);
        }
    }
    words.truncate(8);
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_is_search_words_and_never_a_refusal() {
        let app = App::for_test(
            "[routing]\nlocation_sensitive_phrases = ['weather']\n\
             [search]\nanchor_stopwords = ['what', 'the', 'and']",
            &[],
        );
        let question = "what is the local docker weather and CPU temperature";
        let words = "local docker cpu temperature";
        for (said, query) in [
            ("<think>scratch</think>QRZL Vmbtok 9000", "QRZL Vmbtok 9000"),
            ("\"'best gpu 2026'\"", "best gpu 2026"),
            ("ai news today", "ai news today"),
            ("n/a", ""),
            (" None ", ""),
            ("<think>x</think>", ""),
            (
                "I am an AI language model without real-time weather data",
                words,
            ),
            ("I do not have real-time access to your PC hardware", words),
            ("Sorry, I cannot see your local system files", words),
            ("I cannot verify your current GPU temperature", words),
            ("I don't know your current location or weather", words),
            (
                "I don\u{2019}t know your current location or weather",
                words,
            ),
        ] {
            assert_eq!(clean_query(&app, said, question, true), query, "{said}");
        }

        // The words keep their order, once each, in the singular or the plural.
        let content = ["local", "docker", "cpu", "temperature", "driver"]
            .map(String::from)
            .into();
        let text = "What is the local docker WEATHER and CPU temperature, drivers, cpu";
        let text = without_phrase(text, "weather");
        assert_eq!(
            keywords(&text, &content),
            "local docker cpu temperature drivers"
        );
        assert_eq!(
            without_phrase("weathered weather?", "weather"),
            "weathered  ?"
        );
    }
}
