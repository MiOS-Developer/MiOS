// AI-hint: Finds out whether a turn needs the person's place and none is known, and asks for it instead of guessing a city.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/context/grounding.rs, usr/share/mios/mios.toml
use super::{completion, model};
use crate::{
    app::App,
    ctx,
    kernel::config::{toml_section, Config},
    py,
    routing::sse,
};
use axum::response::Response;
use fancy_regex::Regex as Fancy;
use futures_util::StreamExt;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
    time::Duration,
};

fn fancy(pattern: &str) -> Fancy {
    Fancy::new(&py::ignore_case(pattern)).unwrap_or_else(|e| unreachable!("{e}"))
}

fn plain(pattern: &str) -> Regex {
    Regex::new(&py::ignore_case(pattern)).unwrap_or_else(|e| unreachable!("{e}"))
}

/// The ways a request names its place itself.
static NAMED_PLACE: LazyLock<[Fancy; 4]> = LazyLock::new(|| {
    [
        // weather in Oslo
        fancy(concat!(
            r"\b(?:weather|forecast|restaurants?|things\s+to\s+do|directions\s+to)",
            r"(?:\s+(?:like|right\s+now|today|tonight|tomorrow|this\s+week|for\s+today|for\s+tomorrow))*\s+",
            r"(?:in|for|at|around|near|to)\s+",
            r"(?!me\b|here\b|my\b|the\b|this\b|today\b|tomorrow\b|now\b|home\b|local\b)([A-Za-z][A-Za-z .'-]{1,40})",
        )),
        // in Oslo, what is
        fancy(concat!(
            r"^\s*(?:in|for|at|around|near)\s+",
            r"(?!me\b|here\b|my\b|the\b|this\b|a\b|an\b|our\b|your\b|today\b|tomorrow\b|tonight\b|now\b|",
            r"home\b|local\b|current\b|general\b|example\b|fact\b|short\b|brief\b|real\b|truth\b|",
            r"essence\b|practice\b|theory\b|particular\b|addition\b|case\b|order\b)",
            r"([A-Za-z][A-Za-z .'-]{1,40}?)(?:,|\s+(?:what|whats|what's|how|is|are|check|tell|show|get|give|weather|forecast)\b)",
        )),
        // weather Oslo
        fancy(concat!(
            r"\b(?:weather|forecast)\s+",
            r"(?!today\b|tomorrow\b|tonight\b|now\b|right\b|report\b|reports\b|news\b|update\b|updates\b|",
            r"alert\b|alerts\b|warning\b|warnings\b|radar\b|map\b|maps\b|app\b|widget\b|api\b|data\b|",
            r"info\b|information\b|conditions?\b|forecast\b|weather\b|climate\b|patterns?\b|models?\b|",
            r"phenomen(?:a|on)\b|systems?\b|outlook\b|summary\b|status\b|check\b|service\b|station\b|channel\b|",
            r"accuracy\b|guide\b|help\b|details\b|overview\b|weekend\b|weekly\b|hourly\b|daily\b|",
            r"live\b|real\b|actual\b|current\b|local\b|locally\b|outside\b|indoors?\b|outdoors?\b|out\b|there\b|",
            r"everywhere\b|anywhere\b|somewhere\b|near\b|around\b|here\b|for\b|in\b|at\b|on\b|of\b|to\b|",
            r"from\b|with\b|without\b|is\b|are\b|was\b|were\b|be\b|will\b|would\b|can\b|could\b|should\b|",
            r"may\b|might\b|must\b|do\b|does\b|did\b|has\b|have\b|had\b|looks?\b|looking\b|seems?\b|feels?\b|",
            r"getting\b|going\b|doing\b|being\b|expected\b|supposed\b|this\b|that\b|next\b|like\b|",
            r"and\b|or\b|etc\b|please\b|thanks?\b|works?\b)",
            r"([A-Za-z][a-zA-Z.'-]{2,30})\b",
        )),
        // Oslo weather
        fancy(concat!(
            r"\b(?!what\b|whats\b|what's\b|how\b|when\b|where\b|why\b|who\b|which\b|",
            r"this\b|that\b|these\b|those\b|my\b|your\b|our\b|their\b|his\b|her\b|its\b|the\b|a\b|an\b|",
            r"some\b|any\b|all\b|no\b|is\b|are\b|was\b|were\b|be\b|been\b|being\b|",
            r"can\b|could\b|would\b|will\b|shall\b|should\b|may\b|might\b|must\b|do\b|does\b|did\b|",
            r"get\b|give\b|check\b|show\b|tell\b|find\b|fetch\b|lookup\b|search\b|see\b|know\b|",
            r"explain\b|describe\b|define\b|predict\b|simulate\b|model\b|analyze\b|please\b|hey\b|hi\b|hello\b|",
            r"today(?:'?s)?\b|tomorrow(?:'?s)?\b|tonight(?:'?s)?\b|now\b|current(?:ly)?\b|local(?:ly)?\b|",
            r"nearby\b|here\b|there\b|home\b|outdoor\b|outside\b|live\b|real\b|actual\b|latest\b|recent\b|",
            r"upcoming\b|next\b|weekly\b|weekend\b|daily\b|hourly\b|monthly\b|extended\b|long\b|short\b|",
            r"detailed\b|full\b|quick\b|brief\b|general\b|overall\b|average\b|typical\b|normal\b|",
            r"good\b|bad\b|nice\b|great\b|warm\b|cold\b|hot\b|cool\b|mild\b|rainy\b|sunny\b|cloudy\b|",
            r"windy\b|snowy\b|stormy\b|foggy\b|humid\b|dry\b|wet\b|severe\b|extreme\b|hazardous\b|inclement\b|",
            r"tropical\b|marine\b|aviation\b|space\b|global\b|national\b|regional\b|world(?:wide)?\b|",
            r"city\b|area\b|town\b|village\b|weather\b|forecast\b|climate\b|temperature\b|rain\b|snow\b|",
            r"wind\b|storm\b|sky\b|air\b|season(?:al)?\b|spring\b|summer\b|fall\b|autumn\b|winter\b|",
            r"morning\b|afternoon\b|evening\b|night\b|day\b|week\b|month\b|year\b|",
            r"in\b|on\b|at\b|for\b|to\b|of\b|from\b|with\b|about\b|around\b|near\b|by\b|and\b|or\b|but\b|if\b|as\b)",
            r"([A-Za-z][a-zA-Z.'-]{2,30})(?:'s)?\s+(?:weather|forecast)\b",
        )),
    ]
});
static GREETING: LazyLock<Regex> = LazyLock::new(|| {
    plain(concat!(
        r"^(?:hey|hi|hello|yo|greetings|good\s+(?:morning|afternoon|evening|day)|",
        r"excuse\s+me|pardon\s+me|ok(?:ay)?|alright|dear(?:\s+[a-z0-9._-]+)?)",
        r"(?:\s+[a-z0-9._-]+){0,2}\s*[,;:!]+\s*",
    ))
});
/// Questions about weather as a subject, and requests to write code about it.
static CONCEPT_OR_CODE: LazyLock<Regex> = LazyLock::new(|| {
    plain(concat!(
        r"(?:",
        r"\b(?:explain|describe|define|definition\s+of|meaning\s+of|concept\s+of|theory\s+of|science\s+of|history\s+of|overview\s+of)\b",
        r"|\bhow\s+(?:do|does|did|to)\b",
        r"|\bwhy\s+(?:do|does|did)\b",
        r"|\bwhy\s+(?:is|are)\s+(?:weather|forecasting|forecasts)\b",
        r"|\bwhat\s+(?:do|does|did)\s+.+\bmean\b",
        r"|\bwhat\s+(?:is|are)\s+(?:a|an)\s+",
        r"|\b(?:weather|forecast)\s+(?:models?|phenomen(?:a|on)|patterns?|systems?|theory|science|algorithms?|apis?|widgets?|apps?)\b",
        r"|\b(?:write|create|build|code|implement|generate|develop|draft|program|script)\s+",
        r"(?:a|an|the|some|me\s+a)?\s*(?:[a-z0-9_+-]+\s+){0,2}",
        r"(?:python|js|javascript|typescript|bash|shell|rust|go|java|c\+\+|powershell|code|script|program|app|widget|api|cli|function|class|tool|scraper|bot)\b",
        r"|\b(?:in|using|with)\s+(?:python|javascript|typescript|bash|shell|rust|go|curl)\b",
        r")",
    ))
});
static WHAT_IS_WEATHER: LazyLock<Fancy> = LazyLock::new(|| {
    fancy(concat!(
        r"\bwhat\s+(?:is|are)\s+(?:weather|forecasting|meteorology|climate)\b",
        r"(?=\s*(?:\?|$|(?:models?|patterns?|phenomena|systems?|fronts?|radars?|forecasting|versus|vs|and\s+climate|caused|made)\b))",
    ))
});
static CLAUSE_END: LazyLock<Regex> = LazyLock::new(|| plain(r"[,;]+|\b(?:and|also|plus|then)\b"));
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("[a-z0-9]+").unwrap_or_else(|e| unreachable!("{e}")));
static THOUGHT: LazyLock<Regex> = LazyLock::new(|| plain(r"<think>(?s:.*?)</think>\s*"));

/// Whether the turn needs the person's place while none is known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Missing {
    No,
    /// The place is all the question is about: ask for it.
    Pure,
    /// The rest of the request can be answered without it.
    Mixed,
}

/// `phrase` in `text`, not as a part of a longer word. Both are lower case.
fn has_phrase(text: &str, phrase: &str) -> bool {
    let word = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    text.char_indices().any(|(at, _)| {
        text[at..].starts_with(phrase)
            && !text[..at].ends_with(word)
            && !text[at + phrase.len()..].starts_with(word)
    })
}

/// The texts of a configured list, trimmed and in lower case.
fn words(app: &Arc<App>, section: &str, key: &str) -> Vec<String> {
    toml_section(app, section)[key]
        .as_array()
        .into_iter()
        .flatten()
        .map(|word| py::str_or_empty(word).trim().to_lowercase())
        .filter(|word| !word.is_empty())
        .collect()
}

/// `refined` is None before the turn is planned; `env` is the client environment.
pub fn missing_location(
    app: &Arc<App>,
    text: &str,
    refined: Option<&Value>,
    env: &Value,
) -> Missing {
    let known = |place: &Value| !py::str_or_empty(place).trim().is_empty();
    if known(&env["location"]) || known(&toml_section(app, "identity")["location"]) {
        return Missing::No;
    }
    let lower = text.trim().to_lowercase();
    if lower.is_empty() {
        return Missing::No;
    }
    let needed = refined.is_some_and(|plan| py::truthy(&plan["needs_location"]));
    let phrases = words(app, "routing", "location_sensitive_phrases");
    let sensitive = |text: &str| phrases.iter().any(|phrase| has_phrase(text, phrase));
    if !needed && !sensitive(&lower) {
        return Missing::No;
    }
    let names_place = NAMED_PLACE
        .iter()
        .any(|named| named.is_match(text).unwrap_or(false));
    let about_weather =
        || CONCEPT_OR_CODE.is_match(text) || WHAT_IS_WEATHER.is_match(text).unwrap_or(false);
    if names_place || !needed && about_weather() {
        return Missing::No;
    }
    let mixed = if let Some(plan) = refined {
        let is = |key: &str| py::truthy(&plan[key]);
        let several = plan["intent"] == "multi_task";
        if plan["needs_location"] == false
            && !(is("local_state") || is("web") || is("news") || several)
        {
            return Missing::No;
        }
        is("local_state")
            || is("news")
            || several
            || plan["tasks"]
                .as_array()
                .is_some_and(|tasks| tasks.len() >= 2)
            || py::str_or_empty(&plan["domain_type"]).to_lowercase() == "both"
    } else {
        let bare = GREETING.replace(&lower, "");
        let bare = match bare.trim() {
            "" => lower.as_str(),
            bare => bare,
        };
        let clauses: Vec<&str> = CLAUSE_END
            .split(bare)
            .map(str::trim)
            .filter(|clause| !clause.is_empty())
            .collect();
        let stop: HashSet<String> = words(app, "search", "anchor_stopwords")
            .into_iter()
            .collect();
        let says_more = |clause: &&str| {
            let content = WORD
                .find_iter(clause)
                .filter(|word| !stop.contains(word.as_str()));
            !sensitive(clause) && content.count() >= 2
        };
        clauses.len() >= 2 && clauses.iter().any(says_more)
    };
    if mixed {
        Missing::Mixed
    } else {
        Missing::Pure
    }
}

/// A short question for the person's city, in their language; a fixed one when the model gives none in time.
pub async fn ask_for_location(app: &Arc<App>, text: &str) -> String {
    let limit = match app.part::<Config>().refine_timeout_s {
        0 => 1.5,
        seconds => (seconds as f64).min(1.5),
    };
    let payload = json!({
        "messages": [
            {"role": "system", "content": "You are MiOS AI. The user's request needs their physical \
                location, but none was shared this session. Reply BRIEFLY (1-2 \
                sentences): say you can help but need their city/area, and ask \
                them to name it. Do NOT guess, assume, or state ANY city or \
                country. Reply in the user's language -- English by default, \
                match the user's language only if their message is clearly in \
                it. Plain text only."},
            {"role": "user", "content": format!("{} /no_think", py::head(text, 500))},
        ],
        "stream": false, "temperature": 0.3, "max_tokens": 200,
    });
    let ask = async {
        let lane = model::refine_lane(app).await?;
        model::ask(app, lane, payload, limit).await
    };
    let whole = Duration::try_from_secs_f64(limit + 0.25).unwrap_or_default();
    let reply = match tokio::time::timeout(whole, ask).await {
        Ok(Ok(Some(message))) => model::said(&message),
        _ => String::new(),
    };
    let reply = THOUGHT.replace_all(&reply, "");
    match reply.trim() {
        "" => "I can help with that — but I don't have your location this session. \
               Which city or area should I use?"
            .to_owned(),
        reply => reply.to_owned(),
    }
}

/// `reply` as the whole answer, or as its event stream.
pub fn prompt_response(
    app: &Arc<App>,
    reply: String,
    streaming: bool,
    chat_id: &str,
    model: &str,
) -> Response {
    if !streaming {
        return completion(chat_id, model, &reply);
    }
    let (app, chat_id, model) = (app.clone(), chat_id.to_owned(), model.to_owned());
    super::event_stream(ctx::stream(|out| async move {
        out.send(super::role_chunk(&chat_id, &model)).await;
        say(&app, &out, reply, &chat_id, &model).await;
    }))
}

/// The answer typed out, then the end of the stream.
pub async fn say(app: &Arc<App>, out: &ctx::Yield, text: String, chat_id: &str, model: &str) {
    let mut pieces = sse::stream_answer(app, text, chat_id.to_owned(), model.to_owned());
    while let Some(piece) = pieces.next().await {
        out.send(piece).await;
    }
    out.send(super::stop_chunk(chat_id, model)).await;
    out.send(sse::sse_done()).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::chat::tests::shipped;

    #[test]
    fn only_a_question_without_a_place_asks_for_one() {
        let small = App::for_test(
            "[routing]\nlocation_sensitive_phrases = ['weather', 'forecast', 'near me']\n\
             [search]\nanchor_stopwords = ['the', 'my', 'and']",
            &[],
        );
        let shipped = App::for_test(&shipped(&["routing", "search"]).to_string(), &[]);
        let phrases = words(&shipped, "routing", "location_sensitive_phrases");
        assert!(phrases.contains(&"weather".to_owned()));
        assert!(!phrases
            .iter()
            .any(|phrase| phrase == "local" || phrase == "closest"));

        let nowhere = json!({"location": " "});
        let needed = json!({"intent": "agent", "web": true, "needs_location": true});
        let not_needed = json!({"intent": "chat", "needs_location": false});
        let split = json!({"needs_location": true, "tasks": ["a", "b"]});
        let cases: [(Missing, Option<&Value>, &[&str]); 7] = [
            (
                Missing::No,
                None,
                &[
                    "",
                    "list local git branches",
                    "list local docker containers",
                    "tokyo weather today",
                    "toronto weather",
                    "weather tokyo",
                    "weather İstanbul",
                    "weather ın Ankara",
                    "in Tokyo, what's the weather?",
                    "how do weather models work?",
                    "explain local weather phenomena like tornadoes",
                    "write a python script to fetch local weather",
                ],
            ),
            (
                Missing::Pure,
                None,
                &[
                    "weather today",
                    "local weather",
                    "weather forecast",
                    "current weather",
                    "what's the weather",
                    "what is the weather today",
                    "forecast today",
                    "restaurants near me",
                    "Hey MiOS, what's the weather?",
                    "Hey MiOS, could you please tell me what the current weather conditions and forecast are?",
                    "Hey MiOS, could you please tell me what the current weather conditions and forecast are right now?",
                ],
            ),
            (
                Missing::Mixed,
                None,
                &[
                    "check my PC specs, weather, and news",
                    "hello--how are you today? whats 10 things or more you know about my PC and its hardware, location, time, weather, news, etc? create a detailed report",
                ],
            ),
            (
                Missing::Pure,
                Some(&needed),
                &[
                    "where can I eat?",
                    "Could you please tell me what the current weather forecast is looking like outside for today?",
                ],
            ),
            (
                Missing::No,
                Some(&needed),
                &["what's the weather like in Tokyo?", "Tokyo weather today"],
            ),
            (Missing::Mixed, Some(&split), &["weather"]),
            (
                Missing::No,
                Some(&not_needed),
                &[
                    "weather",
                    "explain local variables in Python",
                    "what is the closest prime number to 100?",
                ],
            ),
        ];
        for (wanted, plan, texts) in cases {
            for text in texts {
                for (label, app) in [("small", &small), ("shipped", &shipped)] {
                    let got = missing_location(app, text, plan, &nowhere);
                    assert_eq!(got, wanted, "{label}: {text} ({plan:?})");
                }
            }
        }
        for (place, wanted) in [("Oslo", Missing::No), ("", Missing::Pure)] {
            let got = missing_location(&small, "weather", None, &json!({"location": place}));
            assert_eq!(got, wanted, "the known place is {place:?}");
        }
    }
}
