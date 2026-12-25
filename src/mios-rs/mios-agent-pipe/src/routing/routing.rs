// AI-hint: Loads the routing domains and phrase lists, and recognises app launches, typed text and launch follow-ups without asking a model.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/routing.py, src/mios-rs/mios-agent-pipe/src/routing/classify.rs, src/mios-rs/mios-agent-pipe/src/server/registries.rs
use std::{
    cmp::Reverse,
    collections::HashSet,
    sync::{Arc, LazyLock},
};

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::{
    app::{App, Part},
    kernel::config,
    memory::pg,
    py,
    server::registries::{RoutingPhrases, VerbSets},
};

/// The capability domains the server started with. Building it reads the config database and may wait for
/// PostgreSQL, so ask for it once before serving, off the async threads.
pub struct RoutingDomains {
    /// `_ROUTING_DOMAINS`: domain to `{"desc": text, "verbs": [names]}`.
    pub domains: Value,
    /// `_ROUTING_ENABLE`
    pub enabled: bool,
}

impl Part for RoutingDomains {
    fn build(app: &App) -> Self {
        let (mut domains, enabled) = match configured_domains(app) {
            Ok(found) => found,
            Err(why) => {
                crate::warning!("routing domains load failed: {why}");
                return RoutingDomains {
                    domains: json!({}),
                    enabled: false,
                };
            }
        };
        // Without the database the configured domains stand.
        if let Ok(rows) = pg::query_blocking(app, "SELECT domain, verb_name FROM domain_verb;") {
            overlay(&mut domains, &rows);
        }
        RoutingDomains {
            domains: Value::Object(domains),
            enabled,
        }
    }
}

/// A list setting as text; absent, null and empty give none.
fn texts(value: &Value) -> Result<Vec<String>, String> {
    match value {
        Value::Array(rows) => Ok(rows.iter().map(py::str).collect()),
        other if !py::truthy(other) => Ok(Vec::new()),
        other => Err(format!("{} is not a list", py::repr(other))),
    }
}

fn configured_domains(app: &App) -> Result<(Map<String, Value>, bool), String> {
    let routing = config::section(&config::effective(app), "routing");
    let enabled = matches!(
        py::str(&routing["router_enable"]).to_lowercase().as_str(),
        "true" | "1" | "yes" | "on"
    );
    let rows = match &routing["domains"] {
        Value::Object(rows) => rows.clone(),
        other if !py::truthy(other) => Map::new(),
        _ => return Err("[routing.domains] is not a table".into()),
    };
    let mut domains = Map::new();
    for (name, row) in rows.iter().filter(|(_, row)| row.is_object()) {
        let desc = row.get("desc").map_or_else(String::new, py::str);
        let verbs = texts(&row["verbs"])?;
        domains.insert(name.clone(), json!({"desc": desc, "verbs": verbs}));
    }
    Ok((domains, enabled))
}

/// A domain the database lists has exactly the database's verbs.
fn overlay(domains: &mut Map<String, Value>, rows: &[Value]) {
    let mut listed: Map<String, Value> = Map::new();
    for row in rows {
        let verbs = listed.entry(py::str(&row["domain"])).or_insert(json!([]));
        if let Value::Array(verbs) = verbs {
            verbs.push(row["verb_name"].clone());
        }
    }
    for (name, verbs) in listed {
        let desc = format!("Database domain {name}");
        let domain = domains.entry(name).or_insert(json!({"desc": desc}));
        domain["verbs"] = verbs;
    }
}

/// The `[routing]` phrase list `key`: lowercased, without duplicates, longest first; empty when it cannot be read.
/// Takes a plain App so that a `Part::build` can call it.
pub fn load_routing_phrases(app: &App, key: &str) -> Vec<String> {
    match texts(&config::section(&config::effective(app), "routing")[key]) {
        Ok(phrases) => longest_first(phrases.iter().map(|p| p.to_lowercase().trim().to_owned())),
        Err(why) => {
            crate::warning!("routing phrases load failed ({key}): {why}");
            Vec::new()
        }
    }
}

fn longest_first(phrases: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut unique: Vec<String> = phrases
        .filter(|phrase| !phrase.is_empty() && seen.insert(phrase.clone()))
        .collect();
    unique.sort_by_key(|phrase| Reverse(py::len(phrase)));
    unique
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// One spelling for the dashes, quotes and spaces people paste; web and other addresses stay as they are.
fn normalize(text: &str) -> String {
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| regex(r"[A-Za-z][A-Za-z0-9+.-]+:\S*"));
    let plain = |span: &str| -> String {
        span.chars()
            .filter(|c| *c != '\u{ad}')
            .map(|c| match c {
                '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{fe58}' | '\u{fe63}' | '\u{ff0d}' => '-',
                '\u{2018}' | '\u{2019}' | '\u{2bc}' => '\'',
                '\u{201c}' | '\u{201d}' => '"',
                other => other,
            })
            .collect()
    };
    let (mut out, mut at) = (String::new(), 0);
    for address in ADDRESS.find_iter(text) {
        out += &plain(&text[at..address.start()]);
        out += address.as_str();
        at = address.end();
    }
    py::squeeze(&(out + &plain(&text[at..])))
}

/// The configured phrases in the form the matching below needs.
struct Matcher {
    /// `type "text"`, and `type text in window`; None without compound actions.
    typed: Option<[Regex; 2]>,
    connective: Option<Regex>,
    followup: Vec<String>,
    retry: Vec<String>,
    exclude: Vec<String>,
}

impl Part for Matcher {
    fn build(app: &App) -> Self {
        let phrases = app.part::<RoutingPhrases>();
        let compile = |pattern: String| {
            Regex::new(&pattern)
                .map_err(|_| crate::warning!("routing: a configured phrase list is no pattern"))
                .ok()
        };
        let action = &phrases.compound_action_alt;
        let connective = &phrases.compound_connective_alt;
        let quoted = compile(py::ignore_case(&format!(
            r#"^\s*(?:[\p{{L}}\p{{N}}_]+\s+){{0,2}}?(?:{action})\b[\s:.\-]*["'‘’“”](.+?)["'‘’“”]"#
        )));
        let into = compile(py::ignore_case(&format!(
            r"^\s*(?:{action})\b[\s:.\-]+(.+?)\s+\b(?:into|in)\b\s+\S"
        )));
        let normal = |list: &[String]| {
            longest_first(
                list.iter()
                    .map(|p| normalize(p).to_lowercase().trim().to_owned()),
            )
        };
        Matcher {
            typed: quoted
                .zip(into)
                .filter(|_| !action.is_empty())
                .map(|(quoted, into)| [quoted, into]),
            connective: (!connective.is_empty())
                .then(|| compile(format!(r"\b(?:{connective})\b")))
                .flatten(),
            followup: normal(&phrases.launch_followup_phrases),
            retry: normal(&phrases.launch_retry_phrases),
            exclude: normal(&phrases.launch_followup_exclude_phrases),
        }
    }
}

fn dispatch(tool: &str, args: Value) -> Value {
    json!({"intent": "dispatch", "tool": tool, "args": args, "_deterministic": true})
}

/// The refined plan (`intent`, `tool`, `args`, `_deterministic`) of an exact launch or type command, else None.
pub fn deterministic_action_route(app: &Arc<App>, user_text: &str) -> Option<Value> {
    let text = normalize(user_text);
    if text.is_empty() || text.contains('?') {
        return None;
    }
    let fastpath = &app.part::<VerbSets>().fastpath;
    let matcher = app.part::<Matcher>();
    if let Some([quoted, into]) = matcher
        .typed
        .as_ref()
        .filter(|_| fastpath.contains("pc_type"))
    {
        let typed = match quoted.captures(&text) {
            Some(found) => found[1].trim().to_owned(),
            None => into.captures(&text).map_or_else(String::new, |found| {
                let marks = ['"', '\'', '‘', '’', '“', '”'];
                found[1].trim().trim_matches(marks).trim().to_owned()
            }),
        };
        if !typed.is_empty() {
            return Some(dispatch("pc_type", json!({"text": typed})));
        }
    }
    let target = launch_target(app, &matcher, &text)?;
    Some(dispatch("open_app", json!({"name": target})))
}

/// The app or address a plain "open X" names.
fn launch_target(app: &App, matcher: &Matcher, text: &str) -> Option<String> {
    static LOCATION: LazyLock<Regex> =
        LazyLock::new(|| regex(&py::ignore_case(r"\s+(?:on|in)\s+\S")));
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| regex(r"^[A-Za-z][A-Za-z0-9+.-]*://\S+$"));
    if py::len(text) > 80 {
        return None;
    }
    let verbs = app.part::<VerbSets>();
    let phrases = app.part::<RoutingPhrases>();
    let (head, rest) = text.split_once(' ')?;
    let head = head.to_lowercase();
    if !verbs
        .launch_triggers
        .contains(head.trim_matches(['.', ',', ':', ';', '!', '"', '\'']))
        || !verbs.fastpath.contains("open_app")
    {
        return None;
    }
    let mut rest = rest.trim_end_matches([' ', '.', ',', '!', ';', ':']);
    loop {
        let low = rest.to_lowercase();
        let ends = |filler: &&String| !filler.is_empty() && low.ends_with(filler.as_str());
        let Some(filler) = phrases.launch_fillers.iter().find(ends) else {
            break;
        };
        let kept = py::len(rest).saturating_sub(py::len(filler));
        rest = py::head(rest, kept).trim_end_matches([' ', ',', '.']);
    }
    let mut words: &[&str] = &rest.split_whitespace().collect::<Vec<_>>();
    while let Some((first, others)) = words.split_first() {
        if !phrases.launch_lead_words.contains(&first.to_lowercase()) {
            break;
        }
        words = others;
    }
    while let Some((last, others)) = words.split_last() {
        if !phrases.launch_trail_words.contains(&last.to_lowercase()) {
            break;
        }
        words = others;
    }
    let target = words.join(" ");
    let low = target.to_lowercase();
    // A location left over asks for a certain place, and a connective for a second thing: neither is part of a name.
    // Web pages have a verb of their own; scripts and local files are never opened from here.
    let refused = words.is_empty()
        || words.len() > 3
        || LOCATION.is_match(&target)
        || matcher
            .connective
            .as_ref()
            .is_some_and(|c| c.is_match(&low))
        || [
            "http://",
            "https://",
            "file://",
            "javascript:",
            "vbscript:",
            "data:",
        ]
        .iter()
        .any(|scheme| low.starts_with(scheme))
        || (target.contains("://") && !ADDRESS.is_match(&target));
    (!refused).then_some(target)
}

/// The first phrase that stands in `text` with no letter or digit against it.
fn bound_phrase<'a>(text: &str, phrases: &'a [String]) -> Option<&'a str> {
    let inside = |c: Option<char>| c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let stands = |phrase: &&String| {
        text.char_indices().any(|(at, _)| {
            text[at..]
                .strip_prefix(phrase.as_str())
                .is_some_and(|after| {
                    !inside(text[..at].chars().next_back()) && !inside(after.chars().next())
                })
        })
    };
    phrases.iter().find(stands).map(String::as_str)
}

/// The refined plan for "try again" or "did it open?" after `last_attempt`
/// (`oscontrol::get_last_launch_attempt`), with `followup_kind`, `matched_phrase` and `last_attempt`.
pub fn match_launch_followup(
    app: &Arc<App>,
    user_text: &str,
    last_attempt: Option<&Value>,
) -> Option<Value> {
    let last = last_attempt.filter(|last| last.is_object())?;
    let full = normalize(user_text).to_lowercase();
    let norm = full.trim_matches([' ', '?', '!', '.', ',', ';', ':', '"', '\'']);
    let matcher = app.part::<Matcher>();
    if norm.is_empty() || py::len(norm) > 120 || bound_phrase(norm, &matcher.exclude).is_some() {
        return None;
    }
    let count = |text: &str| text.split_whitespace().count();
    let words = count(norm);
    let to_agent = |kind: &str, phrase: &str| json!({"intent": "agent", "followup_kind": kind, "matched_phrase": phrase, "last_attempt": last});
    if let Some(phrase) = bound_phrase(norm, &matcher.retry).filter(|_| !full.contains('?')) {
        let phrase_words = count(phrase);
        let allowed = if phrase_words == 1 { 2 } else { 3 };
        let mut args = last["args"].as_object().cloned().unwrap_or_default();
        let given = |key: &str| args.get(key).filter(|value| py::truthy(value));
        let target = Some(&last["target_name"])
            .filter(|name| py::truthy(name))
            .or_else(|| ["name", "app", "url"].into_iter().find_map(given))
            .map_or_else(String::new, |name| py::str(name).trim().to_owned());
        let named = ["name", "app", "url", "title"]
            .into_iter()
            .any(|key| given(key).is_some());
        if !target.is_empty() && !named {
            args.insert("name".into(), Value::String(target));
        }
        if words <= phrase_words + allowed && !args.is_empty() {
            let verb = match py::str_or_empty(&last["verb"]) {
                verb if verb.is_empty() => "open_app".to_owned(),
                verb => verb.trim().to_owned(),
            };
            return Some(if app.part::<VerbSets>().fastpath.contains(&verb) {
                json!({
                    "intent": "dispatch", "tool": verb, "args": args, "_deterministic": true,
                    "followup_kind": "retry", "matched_phrase": phrase, "last_attempt": last,
                })
            } else {
                to_agent("retry", phrase)
            });
        }
    }
    let phrase = bound_phrase(norm, &matcher.followup)?;
    (words <= 8
        && words <= count(phrase) + 5
        && deterministic_action_route(app, user_text).is_none())
    .then(|| to_agent("status", phrase))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOML: &str = r#"
[routing]
router_enable = "Yes"
launch_filler_phrases = ["for me", " On My Desktop", "please", "Please", ""]
remember_trigger_phrases = ["note that", "Remember That"]
broken = "please"
launch_retry_phrases = ["retry", "re-launch", "try again", "launch and verify"]

[routing.domains.web]
desc = "web research"
verbs = ["web_search", "crawl"]
[routing.domains.odd]
[routing.domains]
note = "not a domain"
"#;

    /// The phrases and verb sets of the shipped configuration that the cases below touch.
    fn app() -> Arc<App> {
        let app = App::for_test(TOML, &[]);
        let list = |phrases: &[&str]| -> Vec<String> {
            phrases.iter().map(|phrase| phrase.to_string()).collect()
        };
        app.preset(RoutingPhrases {
            launch_fillers: list(&["on my desktop", "for me", "please"]),
            launch_lead_words: list(&["the", "my"]).into_iter().collect(),
            launch_trail_words: list(&["app", "application"]).into_iter().collect(),
            launch_followup_phrases: list(&["didn’t open", "nothing happened"]),
            launch_retry_phrases: load_routing_phrases(&app, "launch_retry_phrases"),
            launch_followup_exclude_phrases: list(&["explain", "what is", "mean", "means"]),
            remember_triggers: Vec::new(),
            web_search_triggers: Vec::new(),
            web_search_contexts: Vec::new(),
            location_sensitive_phrases: Vec::new(),
            browser_action_alt: String::new(),
            compound_action_alt: "type|write".into(),
            compound_connective_alt: "in|and|then|with|on|to".into(),
        });
        app.preset(VerbSets {
            fastpath: list(&["open_app", "pc_type"]).into_iter().collect(),
            os_control_action: Default::default(),
            launch_triggers: list(&["open", "launch"]).into_iter().collect(),
        });
        app
    }

    #[test]
    fn phrases_and_domains_come_from_the_configuration() {
        let app = App::for_test(TOML, &[]);
        let fillers = ["on my desktop", "for me", "please"];
        for (key, phrases) in [
            ("launch_filler_phrases", &fillers[..]),
            ("remember_trigger_phrases", &["remember that", "note that"]),
            ("missing", &[]),
            ("broken", &[]),
        ] {
            assert_eq!(load_routing_phrases(&app, key), phrases, "{key}");
        }
        assert_eq!(app.part::<RoutingPhrases>().launch_fillers, fillers);

        let (mut domains, enabled) = configured_domains(&app).unwrap();
        assert!(enabled);
        let expected = json!({"web": {"desc": "web research", "verbs": ["web_search", "crawl"]},
            "odd": {"desc": "", "verbs": []}});
        assert_eq!(Value::Object(domains.clone()), expected);
        let rows = [("web", "fetch_page"), ("new", "a"), ("web", "crawl")]
            .map(|(domain, verb)| json!({"domain": domain, "verb_name": verb}));
        overlay(&mut domains, &rows);
        let expected = json!({"web": {"desc": "web research", "verbs": ["fetch_page", "crawl"]},
            "odd": {"desc": "", "verbs": []}, "new": {"desc": "Database domain new", "verbs": ["a"]}});
        assert_eq!(Value::Object(domains), expected);
        for (toml, enabled) in [
            ("[routing]\ndomains = 3", None),
            ("[routing.domains.a]\nverbs = 3", None),
            ("[routing]\nrouter_enable = ' true'", Some(false)),
            ("[routing]\nrouter_enable = true", Some(true)),
        ] {
            let read = configured_domains(&App::for_test(toml, &[]));
            assert_eq!(read.ok().map(|(_, enabled)| enabled), enabled, "{toml}");
        }
    }

    #[test]
    fn plain_commands_and_followups_need_no_model() {
        let app = app();
        let (open, write) = (("open_app", "name"), ("pc_type", "text"));
        let long = format!("open {}", "a".repeat(76));
        #[rustfmt::skip]
        let commands = [
            ("open notepad", Some((open, "notepad"))),
            ("open the calculator app", Some((open, "calculator"))),
            ("Open the Calculator app", Some((open, "Calculator"))),
            ("open spotify for me", Some((open, "spotify"))),
            ("open spotify, for me please!", Some((open, "spotify"))),
            ("open dark\u{2011}theme editor on my desktop", Some((open, "dark-theme editor"))),
            ("open dark\u{2010}theme editor for me", Some((open, "dark-theme editor"))),
            ("open dark\u{2011}theme editor for me", Some((open, "dark-theme editor"))),
            ("open dark\u{2013}theme editor for me", Some((open, "dark-theme editor"))),
            ("open dark\u{2014}theme editor for me", Some((open, "dark-theme editor"))),
            ("open dark\u{2212}theme editor for me", Some((open, "dark-theme editor"))),
            ("“open” scheme://action/1", Some((open, "scheme://action/1"))),
            ("open mycustomscheme://action/1", Some((open, "mycustomscheme://action/1"))),
            ("type 'hello world'", Some((write, "hello world"))),
            ("please now type: “a – b”", Some((write, "a - b"))),
            ("write good morning in notepad", Some((write, "good morning"))),
            ("", None),
            ("open", None),
            ("open the app", None),
            ("open notepad?", None),
            ("what is the weather?", None),
            ("tell me a story", None),
            ("open notepad and type hello", None),
            ("open notepad on monitor", None),
            ("open one two three four", None),
            ("open https://example.com", None),
            ("open http://localhost:8200", None),
            ("open file:///etc/passwd", None),
            ("open javascript:alert(1)", None),
            ("open JavaScript:alert(1)", None),
            ("open x https://example.com", None),
            ("कृपया type 'hello'", None),
            (&long, None),
        ];
        for (text, plan) in commands {
            let plan = plan.map(|((tool, key), value)| dispatch(tool, json!({key: value})));
            assert_eq!(deterministic_action_route(&app, text), plan, "{text}");
        }

        let bare = json!({"verb": "open_app", "target_name": "editor", "args": {}});
        let named = json!({"verb": "open_app", "target_name": "fixture-app",
            "args": {"name": "fixture-app"}, "status": "dispatched_unconfirmed"});
        let other = json!({"verb": "launcher_x", "args": {"url": "x"}});
        let (text, empty) = (json!("editor"), json!({}));
        // The kind of the plan and the phrase that asked for it.
        #[rustfmt::skip]
        let followups = [
            ("Try again, please!", Some(&bare), Some(("open", "try again"))),
            ("try again", Some(&named), Some(("open", "try again"))),
            ("re\u{2011}launch", Some(&bare), Some(("open", "re-launch"))),
            ("re\u{2011}launch", Some(&named), Some(("open", "re-launch"))),
            ("retry", Some(&other), Some(("retry", "retry"))),
            ("it didn’t open", Some(&bare), Some(("status", "didn't open"))),
            ("nothing happened?", Some(&bare), Some(("status", "nothing happened"))),
            ("try again", None, None),
            ("try again", Some(&text), None),
            ("try again", Some(&empty), None),
            ("what is the capital of France", Some(&bare), None),
            ("can you explain what retry means in TCP?", Some(&bare), None),
            ("can you explain what retry means in TCP", Some(&bare), None),
            ("try again?", Some(&bare), None),
            ("please do retry that one", Some(&bare), None),
            ("retrying now", Some(&bare), None),
            ("nothing happened to me on the way to work today", Some(&bare), None),
            ("open nothing happened", Some(&bare), None),
        ];
        for (text, last, plan) in followups {
            let plan = plan.map(|(kind, phrase)| match kind {
                "open" => json!({
                    "intent": "dispatch", "tool": "open_app", "args": {"name": last.unwrap()["target_name"]},
                    "_deterministic": true, "followup_kind": "retry", "matched_phrase": phrase, "last_attempt": last,
                }),
                kind => json!({"intent": "agent", "followup_kind": kind, "matched_phrase": phrase, "last_attempt": last}),
            });
            assert_eq!(
                match_launch_followup(&app, text, last),
                plan,
                "{text} {last:?}"
            );
        }
    }
}
