// AI-hint: Asks the small router model which capability domain a request needs, and corrects its answer from the verb catalog.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/classify.py, src/mios-rs/mios-agent-pipe/src/routing/routing.rs, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock},
};

use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Value};

use super::{
    jsonsalvage::loads_lenient, lanes_resolver, routing::RoutingDomains, verbcatalog::VerbCatalog,
};
use crate::{
    app::{App, Part},
    http,
    kernel::{
        config::{self, Config},
        httpclient,
    },
    py,
};

/// Words that say nothing about the capability a request needs.
#[rustfmt::skip]
const STOPWORDS: [&str; 85] = [
    "the", "and", "for", "that", "this", "with", "from", "into", "your", "you",
    "are", "was", "were", "have", "has", "had", "not", "but", "what", "which",
    "who", "whom", "whose", "when", "where", "why", "how", "can", "could",
    "would", "should", "will", "shall", "may", "might", "does", "did", "done",
    "its", "our", "their", "they", "them", "she", "her", "his", "him", "all",
    "any", "some", "one", "two", "just", "only", "more", "most", "last", "next",
    "about", "over", "under", "right", "now", "here", "there", "then", "also",
    "use", "used", "using", "need", "needs", "want", "please", "tell", "say",
    "show", "give", "get", "set", "make", "take", "already", "yet", "still",
];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// Lower-case words of letters, digits, `_`, `.`, `-` and `/`, one space apart.
fn normalize(text: &str) -> String {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| regex(r"[^\p{L}\p{N}_./-]+"));
    let dashed = text.replace(|c| ('\u{2010}'..='\u{2015}').contains(&c), "-");
    py::squeeze(&OTHER.replace_all(&dashed.to_lowercase(), " "))
}

fn meaningful(word: &str) -> bool {
    py::len(word) >= 3 && !STOPWORDS.contains(&word)
}

fn content_words(normal: &str) -> BTreeSet<String> {
    normal
        .split([' ', '-'])
        .map(|word| word.trim_matches(['.', '_', '-', '/']))
        .filter(|word| meaningful(word))
        .map(str::to_owned)
        .collect()
}

/// What the configuration says a domain is for.
struct Domain {
    name: String,
    /// Words of its description and of its verbs' names.
    words: BTreeSet<String>,
    example_words: BTreeSet<String>,
    /// First words of its verbs' names and examples.
    leads: BTreeSet<String>,
    /// Its verbs' names and examples, each with its content words.
    examples: Vec<(String, BTreeSet<String>)>,
}

impl Domain {
    fn new(name: &str, row: &Value, catalog: &Value) -> Domain {
        let mut domain = Domain {
            name: name.to_owned(),
            words: content_words(&normalize(&py::str_or_empty(&row["desc"]))),
            example_words: BTreeSet::new(),
            leads: BTreeSet::new(),
            examples: Vec::new(),
        };
        for verb in list(&row["verbs"]).iter().map(py::str) {
            let row = &catalog[&verb];
            let model_name = row.get("model_name").map_or_else(String::new, py::str);
            let aliases = list(&row["hidden_aliases"]).iter().map(py::str);
            for name in [verb, model_name].into_iter().chain(aliases) {
                let words = domain.learn(&normalize(&name.replace(['_', '-'], " ")));
                domain.words.extend(words);
            }
            for example in list(&row["examples"]) {
                let words = domain.learn(&normalize(&py::str_or_empty(example)));
                domain.example_words.extend(words);
            }
        }
        domain
    }

    fn learn(&mut self, example: &str) -> BTreeSet<String> {
        let words = content_words(example);
        if let Some(first) = example.split(' ').next().filter(|word| !word.is_empty()) {
            self.examples.push((example.to_owned(), words.clone()));
            if meaningful(first) {
                self.leads.insert(first.to_owned());
            }
        }
        words
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// The verb catalog and the recipes, arranged by domain.
struct Index {
    domains: Vec<Domain>,
    recipe_domain: Option<String>,
    recipes: Vec<String>,
}

impl Part for Index {
    fn build(app: &App) -> Self {
        let recipes = config::section(&config::merged(app), "recipes");
        let recipes = recipes.as_object().into_iter().flat_map(|rows| rows.keys());
        Index::new(
            &app.part::<RoutingDomains>().domains,
            &app.part::<VerbCatalog>().verbs,
            recipes
                .filter(|name| !name.starts_with('_'))
                .map(|name| name.trim().to_lowercase())
                .filter(|name| !name.is_empty())
                .collect(),
        )
    }
}

impl Index {
    fn new(domains: &Value, catalog: &Value, recipes: Vec<String>) -> Index {
        let mut index = Index {
            domains: Vec::new(),
            recipe_domain: None,
            recipes,
        };
        // Without a catalog there is nothing to correct the model from.
        if !py::truthy(catalog) {
            return index;
        }
        for (name, row) in domains.as_object().into_iter().flatten() {
            index.domains.push(Domain::new(name, row, catalog));
            if list(&row["verbs"]).iter().any(|verb| verb == "os_recipe") {
                index.recipe_domain = Some(name.clone());
            }
        }
        index
    }

    /// The model's domain, unless the catalog clearly names another; a small model drifts between domains.
    fn correct(&self, user_text: &str, model: Option<&str>) -> Option<String> {
        let kept = model.map(str::to_owned);
        let text = normalize(user_text);
        let words = content_words(&text);
        if self.domains.is_empty() || words.is_empty() {
            return kept;
        }
        if self.names_recipe(&text) {
            return self.recipe_domain.clone();
        }
        let scores = self.scores(user_text, &text, &words);
        let mut best = 0;
        for (at, score) in scores.iter().enumerate() {
            if *score > scores[best] {
                best = at;
            }
        }
        let (domain, top) = (&self.domains[best], scores[best]);
        let named = Some(domain.name.clone());
        if top <= 0.0 {
            return kept;
        }
        let Some(model) = model else {
            // The model saw conversation: only an unmistakable match overrules that.
            let others = scores.iter().enumerate().filter(|(at, _)| *at != best);
            let runner_up = others.fold(0.0_f64, |most, (_, score)| most.max(*score));
            let known = |word: &&String| {
                domain.words.contains(*word) || domain.example_words.contains(*word)
            };
            let clear = domain.leads.contains(first_word(&text))
                && words.iter().filter(known).count() >= 2
                && top >= 3.25
                && top - runner_up >= 1.75;
            return named.filter(|_| top >= 8.0 || clear);
        };
        let place = self.domains.iter().position(|domain| domain.name == model);
        let current = place.map_or(0.0, |at| scores[at]);
        if (top >= 2.5 && top >= current + 1.5) || (place.is_some() && current == 0.0 && top >= 1.5)
        {
            return named;
        }
        kept
    }

    fn names_recipe(&self, text: &str) -> bool {
        let dashed = text.replace(' ', "-");
        self.recipe_domain.is_some()
            && (text.contains("os recipe")
                || text.contains("os-recipe")
                || ((text.contains("recipe") || text.starts_with("run "))
                    && self.recipes.iter().any(|name| {
                        dashed.contains(name.as_str()) || text.contains(&name.replace('-', " "))
                    })))
    }

    fn scores(&self, user_text: &str, text: &str, words: &BTreeSet<String>) -> Vec<f64> {
        static UNIT: LazyLock<Regex> =
            LazyLock::new(|| regex(&py::ignore_case(r"\b[\w-]+\.service\b")));
        static FILE: LazyLock<Regex> = LazyLock::new(|| {
            regex(&py::ignore_case(
                r"\b[\w-]+\.(?:toml|ya?ml|json|py|rs|txt|md|log|cfg|conf|ini)\b",
            ))
        });
        let mut scores: Vec<f64> = self
            .domains
            .iter()
            // One word is a request only when it names an action of the domain: "screenshot", but not "hello", also
            // when an example types that into a window.
            .map(|domain| {
                if words.len() == 1 && words.is_disjoint(&domain.words) {
                    return 0.0;
                }
                domain
                    .examples
                    .iter()
                    .map(|(example, known)| likeness(text, words, example, known))
                    .sum()
            })
            .collect();
        // A word that few domains know says more than one that many know.
        let mut share = |weight: f64, knows: &dyn Fn(&Domain) -> bool| {
            let holders: Vec<usize> = (0..self.domains.len())
                .filter(|at| knows(&self.domains[*at]))
                .collect();
            if holders.len() <= 3 {
                for at in &holders {
                    scores[*at] += weight / holders.len() as f64;
                }
            }
        };
        for word in words {
            share(2.0, &|domain| domain.words.contains(word));
            share(0.75, &|domain| domain.example_words.contains(word));
        }
        let first = first_word(text);
        share(2.0, &|domain| domain.leads.contains(first));

        let mut cue = |name: &str, weight: f64| {
            if let Some(at) = self.domains.iter().position(|domain| domain.name == name) {
                scores[at] += weight;
            }
        };
        if UNIT.is_match(user_text) {
            cue("system", 8.0);
        }
        let handles_files = [
            "file", "find", "locate", "read", "view", "edit", "open", "search",
        ];
        if FILE.is_match(user_text) && handles_files.iter().any(|word| words.contains(*word)) {
            cue("files", 6.0);
        }
        scores
    }
}

fn first_word(text: &str) -> &str {
    text.split(' ').next().unwrap_or_default()
}

fn likeness(text: &str, words: &BTreeSet<String>, example: &str, known: &BTreeSet<String>) -> f64 {
    if text == example {
        return 10.0;
    }
    if py::len(example) >= 8 && (text.contains(example) || example.contains(text)) {
        return 5.0;
    }
    match known.intersection(words).count() {
        shared if shared >= 2 => shared as f64 / known.len() as f64 * 4.0,
        _ => 0.0,
    }
}

fn question(domains: &serde_json::Map<String, Value>, user_text: &str, model: &str) -> Value {
    let lines: Vec<String> = domains
        .iter()
        .map(|(name, row)| format!("{name}: {}", py::str(&row["desc"])))
        .collect();
    let system = format!(
        "Classify the user request into a capability domain only when one is needed (the kind of capability it needs). \
         Return domain=null for conversation or a reply that needs no listed capability. \
         Do not force conversation into an action or machine-state domain. Domains:\n{}",
        lines.join("\n")
    );
    let answers: Vec<Option<&String>> = domains.keys().map(Some).chain([None]).collect();
    json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user_text},
        ],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "route", "strict": true, "schema": {
                "type": "object",
                "properties": {"domain": {"type": ["string", "null"], "enum": answers}},
                "required": ["domain"], "additionalProperties": false}}},
        "chat_template_kwargs": {"enable_thinking": false},
        "temperature": 0.0, "max_tokens": 30, "stream": false,
    })
}

/// The domain (a key of `RoutingDomains::domains`) the request needs, or None for conversation, when routing is off,
/// or when the model fails: the caller then offers every tool.
pub fn route_domain<'a>(app: &'a Arc<App>, user_text: &'a str) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move {
        let routing = app.part::<RoutingDomains>();
        let domains = routing.domains.as_object()?;
        if !routing.enabled || domains.is_empty() || user_text.trim().is_empty() {
            return None;
        }
        match ask(app, domains, user_text).await {
            Ok(reply) => chosen(app, domains, user_text, &reply?),
            Err(why) => {
                crate::info!("router classify failed (-> full surface): {why}");
                None
            }
        }
    })
}

/// The model's reply; None when its server refused.
async fn ask(
    app: &Arc<App>,
    domains: &serde_json::Map<String, Value>,
    user_text: &str,
) -> Result<Option<Value>, String> {
    let settings = app.part::<Config>();
    let (mut endpoint, mut model) = lanes_resolver::pick_inference_backend(
        app,
        &settings.planner_endpoint,
        &settings.router_model,
        &["MIOS_AGENT_PIPE_PLANNER_ENDPOINT"],
        &["MIOS_AGENT_PIPE_ROUTER_MODEL", "MIOS_MICRO_MODEL"],
        false,
    )
    .await?;
    let pinned = [
        "MIOS_AGENT_PIPE_PLANNER_ENDPOINT",
        "MIOS_AGENT_PIPE_ROUTER_MODEL",
    ];
    if !pinned.iter().any(|key| config::env_set(app, key).is_some()) {
        // The small model sends a story or a translation to the web search; a card does not, and is as fast.
        if let Some(card) = lanes_resolver::leading_card(app).await {
            (endpoint, model) = card;
        }
    }
    let text = py::head(user_text, settings.prefilter_classify_input_chars);
    let limit = settings.prefilter_classify_timeout_s;
    let headers = lanes_resolver::inference_headers(app, &endpoint);
    let request = http::post(
        format!("{endpoint}/chat/completions"),
        &question(domains, text, &model),
    )
    // `post` has set the content type.
    .headers(
        headers
            .into_iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type")),
    )
    .timeout(limit.unwrap_or(settings.planner_timeout_s as f64));
    let response = httpclient::post(app, request)
        .await
        .map_err(|e| e.to_string())?;
    if response.status != 200 {
        return Ok(None);
    }
    response.json().await.map(Some).map_err(|e| e.to_string())
}

/// The text of a chat completion, "" when it has none; None when the reply is not a chat completion.
fn content(reply: &Value) -> Option<&str> {
    let set = |value: &&Value| py::truthy(value);
    let Some(choices) = reply.as_object()?.get("choices").filter(set) else {
        return Some("");
    };
    let Some(message) = choices.get(0)?.as_object()?.get("message") else {
        return Some("");
    };
    match message.as_object()?.get("content").filter(set) {
        Some(content) => content.as_str(),
        None => Some(""),
    }
}

fn chosen(
    app: &App,
    domains: &serde_json::Map<String, Value>,
    user_text: &str,
    reply: &Value,
) -> Option<String> {
    let Some(content) = content(reply) else {
        crate::info!("router classify failed (-> full surface): the reply has another shape");
        return None;
    };
    let answer = loads_lenient(content).unwrap_or_default();
    let model = match &answer["domain"] {
        Value::Null => None,
        Value::String(name) if domains.contains_key(name) => Some(name.as_str()),
        other => {
            crate::info!("router: out-of-enum {} -> full surface", py::repr(other));
            return None;
        }
    };
    let domain = app.part::<Index>().correct(user_text, model);
    let start = py::head(user_text, 48).replace('\n', " ");
    match &domain {
        Some(name) => crate::info!(
            "router: domain={name} (raw={}) <- {start}",
            model.unwrap_or("None")
        ),
        None => crate::info!("router: domain=null <- {start}"),
    }
    domain
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Index {
        let domains = json!({
            "files": {"desc": "find, read, list, or edit LOCAL files", "verbs": ["find_file", "everything_search"]},
            "apps_windows": {"desc": "list installed apps, launch apps, or manage windows", "verbs": ["list_windows", "open_app", "apps"]},
            "code_shell": {"desc": "run code, shell, or named OS recipes", "verbs": ["os_recipe", "run_code"]},
            "system": {"desc": "OS, services, processes, system status", "verbs": ["system_status", "service_status"]},
            "web": {"desc": "web search and news lookup", "verbs": ["web_search"]},
            "memory": {"desc": "recall or store durable memory", "verbs": ["remember", "memory"]},
        });
        let catalog = json!({
            "list_windows": {"examples": ["list my open windows"]},
            "open_app": {"examples": ["open Firefox on my second monitor", "open an editor", "type hello into the editor"]},
            "apps": {},
            "os_recipe": {"examples": ["run the disk-usage recipe"]},
            "run_code": {},
            "find_file": {"model_name": "find_local_file"},
            "everything_search": {},
            "system_status": {"examples": ["check system status"]},
            "service_status": {"examples": ["status of a systemd unit"]},
            "web_search": {"examples": ["search web news"]},
            "remember": {"examples": ["note for later that I prefer dark mode"]},
            "memory": {},
        });
        Index::new(&domains, &catalog, vec!["disk-usage".into()])
    }

    fn app(enabled: bool) -> Arc<App> {
        let app = App::for_test("", &[]);
        app.preset(RoutingDomains {
            domains: json!({"web": {"desc": "web research", "verbs": ["web_search"]}}),
            enabled,
        });
        app.preset(Index::new(
            &app.part::<RoutingDomains>().domains,
            &json!({"web_search": {}}),
            Vec::new(),
        ));
        app
    }

    #[test]
    fn the_catalog_corrects_a_drifting_model() {
        let index = index();
        for (text, model, domain) in [
            ("list my open windows", Some("files"), Some("apps_windows")),
            (
                "run the disk-usage os recipe",
                Some("files"),
                Some("code_shell"),
            ),
            ("run disk usage", Some("files"), Some("code_shell")),
            (
                "Open your dark\u{2011}theme editor for a coding session.",
                Some("web"),
                Some("apps_windows"),
            ),
            (
                "Open your dark\u{2011}theme editor for a coding session.",
                None,
                Some("apps_windows"),
            ),
            ("Open source software history", None, None),
            (
                "check status of mios-agent-pipe.service",
                Some("files"),
                Some("system"),
            ),
            ("read notes.md", None, Some("files")),
            ("notes.md please", None, None),
            ("find the file notes.md", None, Some("files")),
            ("What was the last item number acknowledged?", None, None),
            ("hello", None, None),
            ("hello", Some("web"), Some("web")),
            ("?!", Some("web"), Some("web")),
        ] {
            assert_eq!(index.correct(text, model).as_deref(), domain, "{text}");
        }
        let blind = Index::new(&json!({"web": {}}), &json!({}), Vec::new());
        assert_eq!(
            blind.correct("open an editor", Some("x")).as_deref(),
            Some("x")
        );
    }

    #[test]
    fn the_question_offers_every_domain_and_none() {
        let domains = json!({"web": {"desc": "web research"}, "files": {"desc": "local files"}});
        let body = question(domains.as_object().unwrap(), "hi", "small");
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.ends_with("state domain. Domains:\nweb: web research\nfiles: local files"));
        let schema = &body["response_format"]["json_schema"]["schema"]["properties"]["domain"];
        assert_eq!(schema["enum"], json!(["web", "files", null]));
        assert_eq!(schema["type"], json!(["string", "null"]));
        assert_eq!(body["model"], "small");
    }

    #[test]
    fn only_a_domain_on_offer_is_accepted() {
        let app = app(true);
        let routing = app.part::<RoutingDomains>();
        let domains = routing.domains.as_object().unwrap();
        let reply = |content: Value| json!({"choices": [{"message": {"content": content}}]});
        for (answer, domain) in [
            (
                reply(json!("```json\n{\"domain\": \"web\",}\n```")),
                Some("web"),
            ),
            (reply(json!("{\"domain\": \"bogus\"}")), None),
            (reply(json!("{\"domain\": [1]}")), None),
            (reply(json!("{\"domain\": null}")), None),
            (reply(Value::Null), None),
            (json!({"choices": []}), None),
        ] {
            let got = chosen(&app, domains, "A conversational turn.", &answer);
            assert_eq!(got.as_deref(), domain, "{answer}");
        }
        // The text alone names the domain, but only a well-formed reply may be corrected from it.
        for (answer, domain) in [
            (json!({}), Some("web")),
            (reply(json!("")), Some("web")),
            (reply(json!([{"type": "text"}])), None),
            (json!({"choices": [{"message": null}]}), None),
            (json!([]), None),
        ] {
            let got = chosen(&app, domains, "web search", &answer);
            assert_eq!(got.as_deref(), domain, "{answer}");
        }
    }

    #[tokio::test]
    async fn nothing_is_asked_when_routing_is_off_or_the_text_is_blank() {
        assert_eq!(
            route_domain(&app(false), "do some web research").await,
            None
        );
        assert_eq!(route_domain(&app(true), " \n").await, None);
    }
}
