// AI-hint: The one tool catalogue every AI entry point offers ([ai.tool_catalogue]): its verbs and tool specs, action requests, capability grounding, refusals and the desktop-input approval gate.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py, usr/share/mios/ai/tool-grounding.md, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs, src/mios-rs/mios-agent-pipe/src/dispatch/mod.rs
//! `verb_catalog` is always the verb table, verb key to row. Tools are OpenAI tool specs. `messages` is a request's
//! message list, Null when it has none.
use crate::{
    app::{App, Part},
    ctx,
    dispatch::Proposal,
    kernel::config::{merged, section, toml_section},
    py,
    routing::verbcatalog::verb_to_openai_tool,
};
use axum::http::HeaderMap;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

struct Category {
    name: String,
    verbs: Vec<String>,
    /// Tools the MCP server has itself, which are not verbs.
    mcp_tools: Vec<String>,
    leading: Vec<String>,
    anywhere: Vec<String>,
}

struct Unavailable {
    code: String,
    matches: Vec<String>,
    reason: String,
    alternatives: Vec<String>,
}

/// `[ai.tool_catalogue]` and what it needs of `[routing]` and `[computer_use]`, read once.
struct Catalogue {
    enabled: bool,
    categories: Vec<Category>,
    action_categories: Vec<String>,
    lead_words: Vec<String>,
    /// Where a request splits into clauses.
    clause_end: Option<Regex>,
    refusals: Vec<String>,
    grounding_file: String,
    compact_tool_cap: usize,
    slow_sections: Vec<String>,
    slow_timeout_s: f64,
    unavailable: Vec<Unavailable>,
    require_approval: bool,
    approval_verbs: Vec<String>,
    approval_read_actions: Vec<String>,
}

fn rows(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array().into_iter().flatten()
}

/// The entries of a list as text, without blank ones and repeats.
fn names(list: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for name in rows(list).map(py::str) {
        add(&mut out, name.trim());
    }
    out
}

fn add(out: &mut Vec<String>, name: &str) {
    if !name.is_empty() && !out.iter().any(|have| have == name) {
        out.push(name.to_owned());
    }
}

/// `names` in lower case, longest first so that a phrase wins over a word in it.
fn phrases(list: &Value) -> Vec<String> {
    let lower: Vec<Value> = rows(list)
        .map(|p| py::str(p).to_lowercase().into())
        .collect();
    let mut out = names(&Value::Array(lower));
    out.sort_by_cached_key(|phrase| (std::cmp::Reverse(py::len(phrase)), phrase.clone()));
    out
}

/// An absolute path in the tree MIOS_TOML_ROOT names, when that tree has the file: a checkout reads its own.
fn in_tree(app: &App, path: &str) -> String {
    let root = app.env().get("MIOS_TOML_ROOT").map_or("", String::as_str);
    let own = format!("{}{path}", root.trim_end_matches('/'));
    let has_it = path.starts_with('/') && std::path::Path::new(&own).is_file();
    if has_it {
        own
    } else {
        path.to_owned()
    }
}

impl Part for Catalogue {
    fn build(app: &App) -> Self {
        let table = toml_section(app, "ai.tool_catalogue");
        let desktop = toml_section(app, "computer_use");
        let categories: Vec<Category> = names(&table["categories"])
            .into_iter()
            .filter(|name| table[name].is_object())
            .map(|name| Category {
                verbs: names(&table[&name]["verbs"]),
                mcp_tools: names(&table[&name]["mcp_tools"]),
                leading: phrases(&table[&name]["leading"]),
                anywhere: phrases(&table[&name]["anywhere"]),
                name,
            })
            .collect();
        let joined = phrases(&toml_section(app, "routing")["compound_conjunctions"])
            .iter()
            .map(|word| regex::escape(word))
            .collect::<Vec<_>>()
            .join("|");
        let mut clause_end = r"[.;:!?\n,()\[\]]+".to_owned();
        if !joined.is_empty() {
            clause_end += &format!(r"|\b(?:{joined})\b");
        }
        let unavailable = table["unavailable"].as_object().into_iter().flatten();
        Catalogue {
            enabled: !categories.is_empty() && table["enable"] != false,
            action_categories: names(&table["action_categories"]),
            lead_words: phrases(&table["clause_lead_words"]),
            clause_end: Regex::new(&clause_end)
                .map_err(|_| crate::warning!("[routing].compound_conjunctions is too long"))
                .ok(),
            refusals: phrases(&table["refusal_phrases"]),
            grounding_file: in_tree(app, py::str_or_empty(&table["grounding_file"]).trim()),
            compact_tool_cap: py::int(&table["compact_tool_cap"])
                .and_then(|cap| usize::try_from(cap).ok())
                .unwrap_or(0),
            slow_sections: rows(&table["slow_sections"]).map(py::str).collect(),
            slow_timeout_s: py::float(&table["slow_timeout_s"]).unwrap_or(0.0),
            unavailable: unavailable
                .filter(|(_, cause)| py::truthy(&cause["match"]))
                .map(|(code, cause)| Unavailable {
                    code: code.clone(),
                    matches: phrases(&cause["match"]),
                    reason: py::str_or_empty(&cause["reason"]).trim().to_owned(),
                    alternatives: names(&cause["alternatives"]),
                })
                .collect(),
            require_approval: desktop["require_approval"] == true,
            approval_verbs: names(&desktop["approval_verbs"]),
            approval_read_actions: phrases(&desktop["approval_read_actions"]),
            categories,
        }
    }
}

impl Catalogue {
    /// The wanted categories (None: all), in the order asked for; none while the catalogue is off.
    fn chosen<'a>(&'a self, cats: Option<&'a [String]>) -> Vec<&'a Category> {
        match cats {
            _ if !self.enabled => Vec::new(),
            None => self.categories.iter().collect(),
            Some(cats) => cats
                .iter()
                .filter_map(|cat| self.categories.iter().find(|have| have.name == *cat))
                .collect(),
        }
    }

    fn clauses(&self, text: &str) -> Vec<String> {
        let strip = [' ', '-', '\'', '"'];
        let parts: Vec<&str> = match &self.clause_end {
            Some(end) => end.split(text).collect(),
            None => vec![text],
        };
        let mut out = Vec::new();
        for part in parts {
            let mut clause = part.trim_matches(strip);
            while let Some(word) = self.lead_words.iter().find(|word| starts(clause, word)) {
                clause = clause[word.len()..].trim_matches(strip);
            }
            if !clause.is_empty() {
                out.push(clause.to_owned());
            }
        }
        out
    }

    /// The categories with a phrase that starts a clause of the text or stands anywhere in it.
    fn matching(&self, text: &str) -> Vec<String> {
        let text = normal(text);
        if !self.enabled || text.is_empty() {
            return Vec::new();
        }
        let clauses = self.clauses(&text);
        let hit = |cat: &&Category| {
            let leads = |phrase: &String| clauses.iter().any(|clause| starts(clause, phrase));
            cat.leading.iter().any(leads) || cat.anywhere.iter().any(|phrase| holds(&text, phrase))
        };
        let hits = self.categories.iter().filter(hit);
        hits.map(|cat| cat.name.clone()).collect()
    }
}

/// Lower case, single spaces, and plain dashes and quotes, as the phrases are written.
fn normal(text: &str) -> String {
    let plain = text.chars().map(|c| match c {
        '\u{2010}'..='\u{2015}' => '-',
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201c}' | '\u{201d}' => '"',
        c => c,
    });
    py::squeeze(&plain.collect::<String>().to_lowercase())
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// Whether the text starts with the phrase as whole words.
fn starts(text: &str, phrase: &str) -> bool {
    text.strip_prefix(phrase)
        .is_some_and(|rest| !is_word(rest.chars().next()))
}

/// Whether the phrase stands anywhere in the text as whole words.
fn holds(text: &str, phrase: &str) -> bool {
    text.char_indices()
        .any(|(at, _)| starts(&text[at..], phrase) && !is_word(text[..at].chars().next_back()))
}

/// The name a model sees for a verb.
fn model_name(verb_catalog: &Value, verb: &str) -> String {
    let name = py::str_or_empty(&verb_catalog[verb]["model_name"]);
    match name.trim() {
        "" => verb.to_owned(),
        name => name.to_owned(),
    }
}

/// Verb keys of the categories (None: all) in catalogue order; with a `verb_catalog`, only those it has.
pub fn catalogue_verbs(
    app: &Arc<App>,
    cats: Option<&[String]>,
    verb_catalog: Option<&Value>,
) -> Vec<String> {
    let part = app.part::<Catalogue>();
    let mut out = Vec::new();
    for verb in part.chosen(cats).into_iter().flat_map(|cat| &cat.verbs) {
        if verb_catalog.is_none_or(|catalog| catalog.get(verb).is_some()) {
            add(&mut out, verb);
        }
    }
    out
}

/// The categories' verbs taken in turns, so that a list cut short still has the first tool of each.
pub fn ranked_verbs(app: &Arc<App>, cats: &[String], verb_catalog: &Value) -> Vec<String> {
    let columns: Vec<Vec<String>> = cats
        .iter()
        .map(|cat| catalogue_verbs(app, Some(std::slice::from_ref(cat)), Some(verb_catalog)))
        .collect();
    let mut out = Vec::new();
    for row in 0..columns.iter().map(Vec::len).max().unwrap_or(0) {
        for verb in columns.iter().filter_map(|column| column.get(row)) {
            add(&mut out, verb);
        }
    }
    out
}

/// How many tools a compact lane is offered; 0 when it is not set.
pub fn compact_tool_cap(app: &Arc<App>) -> usize {
    app.part::<Catalogue>().compact_tool_cap
}

/// Seconds a tool may take: `default`, or longer when its row (`verb`) is in a slow section.
pub fn time_limit(app: &Arc<App>, verb: Option<&Value>, default: f64) -> f64 {
    let part = app.part::<Catalogue>();
    let section = verb.map(|row| py::str_or_empty(&row["section"]));
    if part.slow_sections.contains(&section.unwrap_or_default()) {
        return default.max(part.slow_timeout_s);
    }
    default
}

/// The catalogue's tools of the categories (None: all), without the names and verb keys the caller already supplies.
pub fn catalogue_tools(
    app: &Arc<App>,
    verb_catalog: &Value,
    cats: Option<&[String]>,
    exclude_names: &HashSet<String>,
    exclude_verbs: &HashSet<String>,
) -> Vec<Value> {
    catalogue_verbs(app, cats, Some(verb_catalog))
        .into_iter()
        .filter(|verb| !exclude_verbs.contains(verb) && !exclude_names.contains(verb))
        .map(|verb| verb_to_openai_tool(&verb, &verb_catalog[&verb]))
        .filter(|tool| {
            let name = tool_name(tool);
            !name.is_empty() && !exclude_names.contains(&name)
        })
        .collect()
}

/// The name in a tool spec, nested under `function` or not; "" when it has none.
pub fn tool_name(tool: &Value) -> String {
    let nested = &tool["function"]["name"];
    py::str_or_empty(if py::truthy(nested) {
        nested
    } else {
        &tool["name"]
    })
}

/// `tools`, then the catalogue tools of the categories that it lacks.
pub fn merge_catalogue_tools(
    app: &Arc<App>,
    tools: Vec<Value>,
    cats: &[String],
    verb_catalog: &Value,
) -> Vec<Value> {
    let have: HashSet<String> = tools.iter().map(tool_name).collect();
    let verbs = tools
        .iter()
        .map(|tool| py::str_or_empty(&tool["x-mios-verb"]))
        .collect();
    let mut extra = catalogue_tools(app, verb_catalog, Some(cats), &HashSet::new(), &verbs);
    extra.retain(|tool| !have.contains(&tool_name(tool)));
    let mut tools = tools;
    tools.append(&mut extra);
    tools
}

/// The text of each user message that has any.
fn user_texts(messages: &Value) -> Vec<String> {
    let text = |message: &Value| match &message["content"] {
        Value::Array(parts) => {
            let texts = parts.iter().filter(|part| part.is_object());
            let texts = texts.map(|part| py::str_or_empty(&part["text"]));
            texts.collect::<Vec<_>>().join(" ")
        }
        Value::String(text) => text.clone(),
        _ => String::new(),
    };
    rows(messages)
        .filter(|message| message["role"] == "user")
        .map(text)
        .filter(|text| !text.trim().is_empty())
        .collect()
}

/// A longer message than this is a request of its own.
const FOLLOWUP_WORDS: usize = 20;

/// The categories a request matches when one of them is an action, else none. A short follow-up without a match of its
/// own takes those of the user message before it.
pub fn action_match(app: &Arc<App>, text: &str, messages: &Value) -> Vec<String> {
    let part = app.part::<Catalogue>();
    let mut cats = part.matching(text);
    if cats.is_empty() && text.split_whitespace().count() <= FOLLOWUP_WORDS {
        let mut before = user_texts(messages);
        before.pop_if(|last| last.trim() == text.trim());
        cats = before
            .last()
            .map(|last| part.matching(last))
            .unwrap_or_default();
    }
    if !cats.iter().any(|cat| part.action_categories.contains(cat)) {
        cats.clear();
    }
    cats
}

/// The refined plan, changed so that an action request never goes to a chat without tools: it then carries
/// `hint_tools` and `_tool_categories`. Any other request gets `refined` back as it was.
pub fn ensure_action_route(
    app: &Arc<App>,
    refined: Option<Value>,
    text: &str,
    messages: &Value,
    verb_catalog: &Value,
) -> Option<Value> {
    let cats = action_match(app, text, messages);
    if cats.is_empty() {
        return refined;
    }
    let mut plan = match refined {
        Some(Value::Object(plan)) => plan,
        _ => Map::from_iter([
            ("refined_text".to_owned(), text.into()),
            ("web".to_owned(), false.into()),
            ("news".to_owned(), false.into()),
            ("local_state".to_owned(), false.into()),
            ("needs_location".to_owned(), false.into()),
            ("browser_action".to_owned(), false.into()),
        ]),
    };
    let intent = plan.get("intent").unwrap_or(&Value::Null);
    if intent.is_null() || intent == "" || intent == "chat" {
        plan.insert("intent".into(), "agent".into());
        plan.shift_remove("reply");
    }
    let given = plan.get("hint_tools").unwrap_or(&Value::Null);
    let mut hints: Vec<Value> = rows(given)
        .filter(|hint| hint.is_string())
        .cloned()
        .collect();
    for verb in ranked_verbs(app, &cats, verb_catalog) {
        let verb = Value::String(verb);
        if !hints.contains(&verb) {
            hints.push(verb);
        }
    }
    plan.insert("hint_tools".into(), hints.into());
    let web = cats.iter().any(|cat| cat == "web");
    plan.insert("_tool_categories".into(), cats.into());
    if web && !plan.get("web").is_some_and(py::truthy) {
        plan.insert("web".into(), true.into());
    }
    Some(Value::Object(plan))
}

/// `mios-tool-catalogue --grounding`: print the capability text of the settings in use, for the agent's identity file.
pub fn main(app: &Arc<App>, args: &[String]) -> i32 {
    if !args.iter().any(|arg| arg == "--grounding") {
        eprintln!("usage: mios-tool-catalogue --grounding");
        return 2;
    }
    let verbs = section(&merged(app), "verbs");
    println!("{}", grounding_text(app, Some(&verbs)));
    0
}

/// The shared capability text with the catalogue in it, "" when the catalogue is off. Without a `verb_catalog` it names
/// verb keys instead of the names models see.
pub fn grounding_text(app: &Arc<App>, verb_catalog: Option<&Value>) -> String {
    static COMMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)<!--.*?-->").unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
    });
    let part = app.part::<Catalogue>();
    if !part.enabled || part.grounding_file.is_empty() {
        return String::new();
    }
    let body = std::fs::read_to_string(&part.grounding_file).unwrap_or_default();
    let body = COMMENT.replace_all(&body, "");
    if !body.contains("{catalogue}") {
        return body.trim().to_owned();
    }
    let mut lines = Vec::new();
    for cat in &part.categories {
        let mut tools = Vec::new();
        for verb in catalogue_verbs(app, Some(std::slice::from_ref(&cat.name)), verb_catalog) {
            let shown = verb_catalog.map(|catalog| model_name(catalog, &verb));
            add(&mut tools, &shown.unwrap_or(verb));
        }
        cat.mcp_tools.iter().for_each(|tool| add(&mut tools, tool));
        if !tools.is_empty() {
            lines.push(format!("- {}: {}", cat.name, tools.join(", ")));
        }
    }
    body.replace("{catalogue}", &lines.join("\n"))
        .trim()
        .to_owned()
}

/// The first paragraph of `grounding_text` and the tools of the matched categories, for a small prompt.
pub fn compact_grounding(app: &Arc<App>, verb_catalog: &Value, cats: &[String]) -> String {
    let full = grounding_text(app, Some(verb_catalog));
    let mut out = full
        .split("\n\n")
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    if out.is_empty() {
        return out;
    }
    let most = match compact_tool_cap(app) {
        0 => usize::MAX,
        cap => cap,
    };
    let mut tools = Vec::new();
    for verb in ranked_verbs(app, cats, verb_catalog).iter().take(most) {
        add(&mut tools, &model_name(verb_catalog, verb));
    }
    if !tools.is_empty() {
        out += &format!("\nTools for this request: {}.", tools.join(", "));
    }
    out
}

/// True for an answer that says it cannot do what it has tools for.
pub fn is_refusal(app: &Arc<App>, text: &str) -> bool {
    let part = app.part::<Catalogue>();
    let text = normal(text);
    part.enabled && part.refusals.iter().any(|phrase| text.contains(phrase))
}

/// The system message that sends a model back to its tools after a refusal.
pub fn refusal_correction(tool_names: &[String]) -> String {
    let names = tool_names.iter().filter(|name| !name.is_empty()).take(12);
    let names = names.map(String::as_str).collect::<Vec<_>>().join(", ");
    let colon = if names.is_empty() { "" } else { ": " };
    format!(
        "CORRECTION: that answer is wrong. You DO have MiOS tools for this request{colon}{names}. Call the matching \
         tool now instead of telling the user you cannot do it or asking them to do it by hand. If a tool then \
         fails, report its exact error."
    )
}

/// Whether this call sends keyboard, mouse or controller input. `args` is an object.
pub fn operates_desktop(app: &Arc<App>, tool: &str, args: &Value) -> bool {
    let part = app.part::<Catalogue>();
    let action = py::str_or_empty(&args["action"]).trim().to_lowercase();
    part.approval_verbs.iter().any(|verb| verb == tool)
        && !part.approval_read_actions.contains(&action)
}

/// `operates_desktop` while `[computer_use].require_approval` is on.
pub fn approval_required(app: &Arc<App>, tool: &str, args: &Value) -> bool {
    app.part::<Catalogue>().require_approval && operates_desktop(app, tool, args)
}

/// What the model is told about a call that waits for approval. An empty `model_name` shows `tool`.
pub fn approval_reason(tool: &str, model_name: &str) -> String {
    let shown = if model_name.is_empty() {
        tool
    } else {
        model_name
    };
    format!(
        "'{shown}' injects keyboard or mouse input into the desktop and \
         [computer_use].require_approval is on, so it needs the operator's OK and was \
         NOT executed. Tell the user which action is waiting; replying yes in this chat \
         runs it (or approve it via /v1/hitl/approve and retry the same call)."
    )
}

/// A failed dispatch result with `mios_unavailable` {reason_code, reason, alternatives} added when its output names a
/// known cause; any other result as it was.
pub fn annotate_unavailable(app: &Arc<App>, result: Value) -> Value {
    let mut result = result;
    let Some(row) = result.as_object_mut() else {
        return result;
    };
    if row.get("success") == Some(&Value::Bool(true))
        || row.get("hitl_blocked").is_some_and(py::truthy)
        || row.contains_key("mios_unavailable")
    {
        return result;
    }
    let said = [
        "stderr", "output", "stdout", "error", "reason", "detail", "result",
    ]
    .map(|key| row.get(key).map(py::str_or_empty).unwrap_or_default())
    .join(" ");
    let said = normal(&said);
    let part = app.part::<Catalogue>();
    let known = |cause: &&Unavailable| cause.matches.iter().any(|phrase| said.contains(phrase));
    if let Some(cause) = part.unavailable.iter().find(known) {
        row.insert(
            "mios_unavailable".into(),
            json!({"reason_code": cause.code, "reason": cause.reason, "alternatives": cause.alternatives}),
        );
    }
    result
}

/// What the user is told about an unavailable condition, by its code; "" for an unknown one.
pub fn unavailable_text(app: &Arc<App>, code: &str) -> String {
    let part = app.part::<Catalogue>();
    let known = |cause: &&Unavailable| cause.code == code && !cause.reason.is_empty();
    let Some(cause) = part.unavailable.iter().find(known) else {
        return String::new();
    };
    if cause.alternatives.is_empty() {
        return cause.reason.clone();
    }
    let instead = cause.alternatives.join("; ");
    format!("{} What I can do instead: {instead}.", cause.reason)
}

/// A key that stays the same through a conversation whose client sends no chat id: from its headers, its `user`, or its
/// first user message.
pub fn conversation_key(body: &Value, headers: &HeaderMap) -> Option<String> {
    for (name, client) in [
        ("x-openwebui-chat-id", "openwebui"),
        ("x-mios-session-id", "mios"),
        ("x-hermes-session-id", "hermes"),
    ] {
        let sent = headers.get(name).map(|value| value.as_bytes());
        let id: String = sent
            .unwrap_or_default()
            .iter()
            .copied()
            .map(char::from)
            .collect();
        if !id.trim().is_empty() {
            return Some(format!("{client}:{}", py::head(id.trim(), 128)));
        }
    }
    let short = |text: &str| {
        let digest = Sha256::digest(text.trim());
        digest[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let user = py::str_or_empty(&body["user"]);
    if !user.trim().is_empty() {
        return Some(format!("user:{}", short(&user)));
    }
    let texts = user_texts(&body["messages"]);
    Some(format!("conv:{}", short(texts.first()?)))
}

/// The question about the action this turn proposed and did not run (dispatch's proposal variable), or "".
pub fn pending_approval_note() -> String {
    let Some(held) = ctx::get::<Proposal>().filter(|held| !held.tool.is_empty()) else {
        return String::new();
    };
    let block = py::dumps_utf8(&json!({"mios_proposed_action": {
        "tool": held.tool, "args": held.args, "action_hash": held.action_hash, "reply_yes_to_run": true,
    }}));
    format!(
        "> **Proposed action - needs your OK.** `{}` is gated for approval, so it did **not** run yet. Reply **yes** \
         to run it now, or **no** to skip.\n\n```json\n{block}\n```",
        held.tool
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// The shipped configuration, with the shipped capability text.
    fn shipped() -> (Arc<App>, Value) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        let mut table: toml::Table = text.parse().unwrap();
        let verbs = py::from_toml(&table["verbs"]);
        table.retain(|name, _| ["ai", "routing", "computer_use"].contains(&name));
        let grounding = root.join("usr/share/mios/ai/tool-grounding.md");
        table["ai"]["tool_catalogue"]["grounding_file"] = grounding.to_str().unwrap().into();
        (App::for_test(&table.to_string(), &[]), verbs)
    }

    fn cats(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    /// A small configuration, its verbs, and the folder that holds its capability text.
    fn small() -> (Arc<App>, Value, tempfile::TempDir) {
        let toml = r#"
[ai.tool_catalogue]
compact_tool_cap = 3
grounding_file = ""
categories = ["desktop", "apps", "web", "terminal", "gone"]
action_categories = ["desktop", "apps"]
clause_lead_words = ["please", "can you"]
desktop = { verbs = ["pc_type", "pc_key"], leading = ["type", "take a screenshot"] }
apps = { verbs = ["open_app", "apps", "unknown"], leading = ["open"] }
web = { verbs = ["web_search"], anywhere = ["latest"] }
terminal = { verbs = ["shell"], mcp_tools = ["tmux_open", "shell_facing"] }
[routing]
compound_conjunctions = ["and"]
[verbs]
pc_type = { model_name = "type_text", desc = "Type" }
pc_key = {}
open_app = { model_name = "launch_app" }
apps = {}
web_search = {}
shell = { model_name = "shell_facing" }
"#;
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("grounding.md");
        let text = "<!-- a\nnote -->\nYou DO have tools. \n\nNow:\n{catalogue}\n\nEnd <!-- x -->\n";
        std::fs::write(&file, text).unwrap();
        let mut table: toml::Table = toml.parse().unwrap();
        table["ai"]["tool_catalogue"]["grounding_file"] = file.to_str().unwrap().into();
        let verbs = py::from_toml(&table["verbs"]);
        (App::for_test(&table.to_string(), &[]), verbs, folder)
    }

    fn check(table: Value) {
        for row in rows(&table) {
            assert_eq!(row[1], row[2], "{}", row[0]);
        }
    }

    #[test]
    fn a_checkout_reads_its_own_capability_text() {
        let tree = tempfile::tempdir().unwrap();
        let shipped = tree.path().join("shipped.md");
        std::fs::write(&shipped, "text").unwrap();
        let shipped = shipped.to_str().unwrap();
        let root = tree.path().join("checkout");
        let copy = format!("{}{shipped}", root.display());
        std::fs::create_dir_all(std::path::Path::new(&copy).parent().unwrap()).unwrap();
        std::fs::write(&copy, "text").unwrap();
        let root = root.to_str().unwrap();
        let slash = format!("{root}/");
        for (root, path, want) in [
            (root, shipped, copy.as_str()),
            (&slash, shipped, &copy),
            ("", shipped, shipped),
            ("/", shipped, shipped),
            (root, "/not/there.md", "/not/there.md"),
            (root, "shipped.md", "shipped.md"),
            (root, "", ""),
        ] {
            let app = App::for_test("", &[("MIOS_TOML_ROOT", root)]);
            assert_eq!(in_tree(&app, path), want, "{root}: {path}");
        }
    }

    #[test]
    fn the_shipped_catalogue_routes_gates_and_explains() {
        let (app, verbs) = shipped();
        let matches = json!([
            ["open notepad and type hello", ["desktop", "apps"]],
            [
                "Create a file on my desktop with the latest Toronto news",
                ["files", "web"]
            ],
            ["take a screenshot", ["desktop"]],
            [
                "just get the latest and open notepad directly and type directly into it",
                ["desktop", "apps", "web"]
            ],
            ["could you please — ‘open’ Notepad", ["apps"]],
            ["so, then: run the command ls (in tmux)", ["terminal"]],
            ["I reopened the case yesterday", []],
            ["openings and typewriters", []],
            ["the grand opening, open-minded", ["apps"]],
            ["hello! how are you today MiOS? :)", []],
            ["search the web for rust news", []],
            ["xtmux", []],
            [" ", []],
        ]);
        for row in rows(&matches) {
            let got = action_match(&app, row[0].as_str().unwrap(), &Value::Null);
            assert_eq!(json!(got), row[1], "{}", row[0]);
        }
        let part = app.part::<Catalogue>();
        assert_eq!(part.matching("the weather"), ["web"], "not an action");
        assert_eq!(part.matching("the weatherman"), [""; 0], "part of a word");
        let talk = json!([
            {"role": "user", "content": [{"type": "text", "text": "Open Notepad"}, "x", {"text": "and type hello"}]},
            {"role": "assistant", "content": "I cannot."},
            {"role": "user", "content": "yes you can, do it"},
        ]);
        let follow = |text: &str| action_match(&app, text, &talk);
        let yes = json!([{"role": "user", "content": "yes"}]);
        let open = json!([{"role": "user", "content": "open notepad"}]);
        check(json!([
            [
                "a short follow-up",
                follow(" yes you can, do it"),
                ["desktop", "apps"]
            ],
            [
                "20 words",
                action_match(&app, &"word ".repeat(20), &open),
                ["apps"]
            ],
            [
                "21 words",
                action_match(&app, &"word ".repeat(21), &open),
                []
            ],
            ["nothing before it", action_match(&app, "yes", &yes), []],
        ]));

        let refuses = |text: &str| is_refusal(&app, text);
        check(json!([
            [
                "cannot",
                refuses("I'm sorry, but I don't have the ability to open files on your desktop."),
                true
            ],
            [
                "curly quote",
                refuses("I\u{2019}m not able to  open Notepad on your desktop."),
                true
            ],
            [
                "an answer",
                refuses("Opened Notepad and typed hello."),
                false
            ],
        ]));

        let off = "[computer_use]\nrequire_approval = \"true\"\napproval_verbs = [\"pc_type\"]\n";
        let off = App::for_test(off, &[]);
        let gated = |app, tool, args| {
            json!([
                operates_desktop(app, tool, args),
                approval_required(app, tool, args)
            ])
        };
        let calls = json!([
            ["pc_type", {"text": "hello"}, true],
            ["windows_input", {"action": "type"}, true],
            ["windows_input", {"action": ""}, true],
            ["windows_input", {"action": " Find "}, false],
            ["open_app", {"name": "notepad"}, false],
        ]);
        for row in rows(&calls) {
            let got = gated(&app, row[0].as_str().unwrap(), &row[1]);
            assert_eq!(got, json!([row[2], row[2]]), "{row}");
        }
        // Only a real `true` switches the gate on.
        assert_eq!(
            gated(&off, "pc_type", &Value::Null),
            json!([true, false]),
            "gate off"
        );

        let down = "mios-pc-control: Executor  request failed (URLError)";
        let results = json!([
            ["input_injection_blocked", {"success": false, "stdout": "{\"reason\": \"input_injection_blocked\"}",
                "stderr": "executor verdict is unconfirmed"}],
            ["executor_unreachable", {"stderr": down}],
            [null, {"success": true, "stderr": down}],
            [null, {"hitl_blocked": true, "stderr": down}],
            [null, {"success": false, "stderr": "x"}],
            [null, [down]],
        ]);
        for row in rows(&results) {
            let mut got = annotate_unavailable(&app, row[1].clone());
            let cause = got
                .as_object_mut()
                .and_then(|got| got.shift_remove("mios_unavailable"));
            assert_eq!(json!(cause)["reason_code"], row[0], "{}", row[1]);
            assert_eq!(got, row[1], "the rest stays: {}", row[1]);
        }
        let lane = unavailable_text(&app, "lane_unavailable");
        assert!(
            lane.contains("nothing changed")
                && lane.contains(". What I can do instead: retry")
                && lane.ends_with('.'),
            "{lane}"
        );
        let limit = |section: &str| time_limit(&app, Some(&json!({"section": section})), 24.0);
        check(json!([
            ["unknown cause", unavailable_text(&app, "x"), ""],
            ["slow section", limit("Package management"), 900.0],
            ["other section", limit("Web"), 24.0],
            ["no verb", time_limit(&app, None, 24.0), 24.0],
            ["tools for a compact lane", compact_tool_cap(&app), 8],
        ]));
        let full = grounding_text(&app, Some(&verbs));
        assert!(
            full.contains("launch_windows_app")
                && !full.contains("{catalogue}")
                && !full.contains("<!--"),
            "{full}"
        );
    }

    #[tokio::test]
    async fn a_small_catalogue_gives_exact_texts_plans_and_tools() {
        let (app, verbs, folder) = small();
        // Plans compare as text: their key order goes to the client.
        let chat =
            json!({"intent": "chat", "reply": "hi", "hint_tools": ["mine", 3], "news": true});
        let plans = json!([
            ["open notepad and get the latest", chat, r#"{"intent": "agent", "hint_tools": ["mine", "open_app", "web_search", "apps"], "news": true, "_tool_categories": ["apps", "web"], "web": true}"#],
            ["take a screenshot", null, r#"{"refined_text": "take a screenshot", "web": false, "news": false, "local_state": false, "needs_location": false, "browser_action": false, "intent": "agent", "hint_tools": ["pc_type", "pc_key"], "_tool_categories": ["desktop"]}"#],
            ["open notepad", {"intent": "dispatch", "reply": "r"}, r#"{"intent": "dispatch", "reply": "r", "hint_tools": ["open_app", "apps"], "_tool_categories": ["apps"]}"#],
            ["the latest rust news", chat, py::dumps(&chat)],
            ["hello", null, "null"],
        ]);
        for row in rows(&plans) {
            let given = Some(row[1].clone()).filter(|plan| !plan.is_null());
            let text = row[0].as_str().unwrap();
            let got = ensure_action_route(&app, given, text, &Value::Null, &verbs);
            assert_eq!(py::dumps(&json!(got)), row[2], "{text}: {}", row[1]);
        }

        let compact = |wanted: &[&str]| compact_grounding(&app, &verbs, &cats(wanted));
        let names = |tools: &[Value]| tools.iter().map(tool_name).collect::<Vec<_>>();
        let own = vec![
            json!({"type": "function", "function": {"name": "apps"}}),
            json!({"name": "mine", "x-mios-verb": "pc_type"}),
        ];
        let merged = merge_catalogue_tools(&app, own, &cats(&["desktop", "apps"]), &verbs);
        // A name the caller has also stands for the verb of that key.
        let taken = cats(&["open_app", "type_text"]).into_iter().collect();
        let taken_verb = cats(&["web_search"]).into_iter().collect();
        let tools = catalogue_tools(&app, &verbs, None, &taken, &taken_verb);
        check(json!([
            ["grounding", grounding_text(&app, Some(&verbs)), "You DO have tools. \n\nNow:\n- desktop: type_text, pc_key\n- apps: launch_app, apps\n- web: web_search\n- terminal: shell_facing, tmux_open\n\nEnd"],
            ["grounding by verb", grounding_text(&app, None), "You DO have tools. \n\nNow:\n- desktop: pc_type, pc_key\n- apps: open_app, apps, unknown\n- web: web_search\n- terminal: shell, tmux_open, shell_facing\n\nEnd"],
            ["compact", compact(&["desktop", "apps"]), "You DO have tools.\nTools for this request: type_text, launch_app, pc_key."],
            ["compact without a match", compact(&[]), "You DO have tools."],
            ["merged", names(&merged), ["apps", "mine", "pc_key", "launch_app"]],
            ["not taken", names(&tools), ["pc_key", "apps", "shell_facing"]],
            ["correction", refusal_correction(&cats(&["", "a", "b"])), "CORRECTION: that answer is wrong. You DO have MiOS tools for this request: a, b. Call the matching tool now instead of telling the user you cannot do it or asking them to do it by hand. If a tool then fails, report its exact error."],
        ]));
        folder.close().unwrap();
        check(json!([
            ["grounding without its file", grounding_text(&app, None), ""],
            ["compact without its file", compact(&["apps"]), ""],
        ]));

        let on = "[ai.tool_catalogue]\nenable = true\ncategories = [\"apps\"]\nrefusal_phrases = [\"i can't\"]\napps = { verbs = [\"open_app\"], leading = [\"open\"] }\n";
        let known = json!({"open_app": {}});
        for (toml, offered) in [
            ("", &[][..]),
            (&on.replace("true", "false"), &[]),
            (on, &["open_app"]),
        ] {
            let app = App::for_test(toml, &[]);
            let got = json!([
                catalogue_verbs(&app, None, None),
                catalogue_verbs(&app, None, Some(&known)),
                catalogue_verbs(&app, None, Some(&json!({}))),
                action_match(&app, "open it", &Value::Null),
                grounding_text(&app, None),
                is_refusal(&app, "Sorry, I can\u{2019}t."),
                approval_required(&app, "pc_type", &json!({})),
            ]);
            let want = json!([offered, offered, [], [], "", toml == on, false]);
            assert_eq!(got, want, "{toml}");
        }

        let first = json!({"role": "user", "content": " open notepad é "});
        let keys = json!([
            ["conv:86398d4b7271ff0ae75f09d2", {}, {"messages": [{"role": "system", "content": "s"}, first]}],
            ["conv:86398d4b7271ff0ae75f09d2", {}, {"messages": [first, {"role": "user", "content": "yes"}]}],
            ["user:bb82030dbc2bcaba32a90bf2", {}, {"user": " u1 ", "messages": [first]}],
            [null, {}, {"messages": []}],
            ["hermes:h", {"x-hermes-session-id": "h", "x-openwebui-chat-id": " "}, {}],
            [format!("openwebui:{}", "a".repeat(128)), {"x-hermes-session-id": "h", "x-openwebui-chat-id": "a".repeat(200)}, {}],
        ]);
        for row in rows(&keys) {
            let sent: HashMap<String, String> = serde_json::from_value(row[1].clone()).unwrap();
            let sent = HeaderMap::try_from(&sent).unwrap();
            assert_eq!(json!(conversation_key(&row[2], &sent)), row[0], "{row}");
        }

        ctx::scope(async {
            assert_eq!(pending_approval_note(), "", "nothing is held");
            ctx::set(Proposal {
                tool: "pc_type".into(),
                args: json!({"text": "é"}),
                action_hash: "h".into(),
            });
            assert_eq!(pending_approval_note(), "> **Proposed action - needs your OK.** `pc_type` is gated for approval, so it did **not** run yet. Reply **yes** to run it now, or **no** to skip.\n\n```json\n{\"mios_proposed_action\": {\"tool\": \"pc_type\", \"args\": {\"text\": \"é\"}, \"action_hash\": \"h\", \"reply_yes_to_run\": true}}\n```");
        })
        .await;
    }
}
