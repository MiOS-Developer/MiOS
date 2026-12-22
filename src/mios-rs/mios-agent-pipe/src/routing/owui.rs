// AI-hint: Recognises Open WebUI's background task prompts and takes the person's own question out of its templates.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/owui.py, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use crate::py;
use regex::Regex;
use std::sync::LazyLock;

const TEMPLATE_MARKERS: [&str; 5] = [
    "respond to the user query using the provided context",
    "generate a concise",
    "broad tags categorizing",
    "analyze the chat history",
    "you are an autocompletion",
];

const TASK_PROMPT_PREFIXES: [&str; 13] = [
    "output a 3 to 6 word title for this chat",
    "output 1 to 3 short topic tags for this chat",
    "suggest 3 short follow up actions",
    "continue the user partial input naturally",
    "### task:\ngenerate a concise",
    "### task:\ngenerate 1-3 broad tags",
    "### task:\nsuggest 3-5 relevant follow-up",
    "### task:\nanalyze the chat history",
    "### task:\nyou are an autocompletion",
    "### task:\ngenerate search queries",
    "summarize the conversation history",
    "create a compact summary of",
    "### task:\nsummarize the conversation history",
];

/// What the first 400 characters of a "### Task:" prompt of its own say.
const TASK_HEAD_MARKERS: [&str; 8] = [
    "generate a concise",
    "broad tags categorizing",
    "relevant follow-up",
    "follow-up questions",
    "autocompletion",
    "search queries",
    "summarize the conversation",
    "compacted out of",
];

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// True for a title, tags, follow-up, autocomplete, search-query or summary prompt, which must skip planning.
pub fn is_owui_task_prompt(text: &str) -> bool {
    let norm = text
        .trim_start()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .to_lowercase();
    if TASK_PROMPT_PREFIXES.iter().any(|p| norm.starts_with(p)) {
        return true;
    }
    let head = py::head(&norm, 400);
    norm.starts_with("### task:") && TASK_HEAD_MARKERS.iter().any(|m| head.contains(m))
}

/// The person's question without the template around it; `text` itself when there is no template.
pub fn strip_owui_scaffold(text: &str) -> String {
    static TAGS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        ["user_query", "query", "question", "prompt"]
            .map(|tag| regex(&format!(r"(?is)<{tag}>\s*(.*?)\s*</{tag}>")))
    });
    static CONTEXT_END: LazyLock<Regex> = LazyLock::new(|| regex("(?i)</context>"));
    static TASK: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)###\s*task\s*:"));

    let low = text.to_lowercase();
    let has_template = TEMPLATE_MARKERS.iter().any(|m| low.contains(m))
        || (low.contains("### task:") && low.contains("</context>"))
        || low.contains("<user_query>");
    if !has_template {
        return text.to_owned();
    }
    for tag in TAGS.iter() {
        let inside = tag.captures(text).map_or("", |found| {
            found.get(1).map_or("", |inside| inside.as_str().trim())
        });
        if !inside.is_empty() {
            return inside.to_owned();
        }
    }
    if let Some(end) = CONTEXT_END.find(text) {
        let after = text[end.end()..].trim();
        let low = after.to_lowercase();
        if !after.is_empty() && !low.contains("### task:") && !low.contains("<context>") {
            return after.to_owned();
        }
    }
    let before = TASK
        .find(text)
        .map_or(text, |task| &text[..task.start()])
        .trim();
    let low = before.to_lowercase();
    if !before.is_empty() && !low.contains("<context>") && !low.contains("</context>") {
        return before.to_owned();
    }
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAG: &str = "### Task:\nRespond to the user query using the provided context.\n";

    #[test]
    fn the_question_comes_out_of_its_template() {
        for (text, question) in [
            ("Is 3 < 5 and is x<y in math?", "Is 3 < 5 and is x<y in math?"),
            ("### Task: write a haiku", "### Task: write a haiku"),
            ("Explain the </context> XML tag.", "Explain the </context> XML tag."),
            ("   \n\t  ", "   \n\t  "),
            ("", ""),
            ("{RAG}<context>\nParis.\n</context>\nHow tall is it?\nIn metres.\n", "How tall is it?\nIn metres."),
            ("{RAG}<context>c</context>\n<question> Why\nso? </question>", "Why\nso?"),
            ("<USER_QUERY>Just the question</User_Query>", "Just the question"),
            ("Real question.\n{RAG}<context>c</context>\n<user_query>  </user_query>", "<user_query>  </user_query>"),
            ("Summarize the document.\n\n{RAG}<context>body</context>", "Summarize the document."),
            ("Generate a concise, 3-5 word title.\nChat:\nUser: hello\n", "Generate a concise, 3-5 word title.\nChat:\nUser: hello"),
            ("RESPOND TO THE USER QUERY USING THE PROVIDED CONTEXT.\n<CONTEXT>c</CONTEXT>\nThe question.", "The question."),
            ("Leading question.\n{RAG}<context>c</context>\n### Task: more", "Leading question."),
            ("{RAG}<context>c</context>", "{RAG}<context>c</context>"),
        ] {
            let text = text.replace("{RAG}", RAG);
            let got = strip_owui_scaffold(&text);
            assert_eq!(got, question.replace("{RAG}", RAG));
        }
    }

    #[test]
    fn background_tasks_are_recognised() {
        let long = format!("### Task:\n{} search queries", "x".repeat(400));
        for (text, task) in [
            ("Output a 3 to 6 word title for this chat, please", true),
            ("  ### Task:\r\nGenerate a concise, 3-5 word title", true),
            ("### Task:\nSuggest 3-5 relevant follow-up questions.", true),
            ("### Task:\nWrite xxxxxxxxxxxxxxxxxxxx search queries", true),
            ("### Task: write a haiku", false),
            ("What is my GPU?", false),
            ("", false),
            (long.as_str(), false),
        ] {
            assert_eq!(is_owui_task_prompt(text), task, "{text}");
        }
    }
}
