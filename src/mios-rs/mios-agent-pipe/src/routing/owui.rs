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
    fn templates_and_background_tasks_are_recognised() {
        // {RAG} stands for the template's first lines; "=" is the text itself.
        #[rustfmt::skip]
        let templates = [
            ("What is the capital of France?", "="),
            ("Please add this task to my list and remind me tomorrow.", "="),
            ("Is 3 < 5 and is x<y in math?", "="),
            ("### Task: write a haiku", "="),
            ("Explain the </context> XML tag.", "="),
            ("   \n\t  ", "="),
            ("", "="),
            ("{RAG}### Guidelines:\n- be concise\n<context>\nParis.\n</context>\nHow tall is it?", "How tall is it?"),
            ("{RAG}<context>\nParis.\n</context>\nHow tall is it?\nIn metres.\n", "How tall is it?\nIn metres."),
            ("{RAG}<context>c</context>\n<user_query>What is photosynthesis?</user_query>", "What is photosynthesis?"),
            ("{RAG}<context>c</context>\n<query>Genuine query text here</query>", "Genuine query text here"),
            ("{RAG}<context>c</context>\n<question> Why\nso? </question>", "Why\nso?"),
            ("{RAG}<context>c</context>\n<prompt>Genuine prompt text here</prompt>", "Genuine prompt text here"),
            ("<USER_QUERY>Just the question</User_Query>", "Just the question"),
            ("Real question.\n{RAG}<context>c</context>\n<user_query>  </user_query>", "<user_query>  </user_query>"),
            ("Summarize the document.\n\n{RAG}<context>body</context>", "Summarize the document."),
            ("Summarize it.\n\n{RAG}### Guidelines:\n- cite sources\n<context>body</context>", "Summarize it."),
            ("Generate a concise, 3-5 word title.\nChat:\nUser: hello\n", "Generate a concise, 3-5 word title.\nChat:\nUser: hello"),
            ("Generate a concise, 3-5 word title.\nChat:\nUser: hello\nAssistant: hi", "="),
            ("RESPOND TO THE USER QUERY USING THE PROVIDED CONTEXT.\n<CONTEXT>c</CONTEXT>\nThe question.", "The question."),
            ("### Task:\nDo the thing.\n<context>c</context>\nGenuine combo question?", "Genuine combo question?"),
            ("Leading question.\n{RAG}<context>c</context>\n### Task: more", "Leading question."),
            ("{RAG}<context>c</context>", "="),
        ];
        let mut cases: Vec<_> = templates
            .map(|(text, question)| {
                let text = text.replace("{RAG}", RAG);
                let question = if question == "=" { &text } else { question };
                (text.clone(), question.to_owned())
            })
            .into();
        for marker in [
            "respond to the user query using the provided context",
            "generate a concise",
            "broad tags categorizing",
            "analyze the chat history",
            "you are an autocompletion",
        ] {
            let text = format!("Text that {marker} and more.\n<context>c</context>\nQUESTION");
            cases.push((text, "QUESTION".into()));
        }
        for (text, question) in cases {
            assert_eq!(strip_owui_scaffold(&text), question, "{text}");
            assert_eq!(strip_owui_scaffold(&question), question, "again: {text}");
        }

        let long = format!("### Task:\n{} search queries", "x".repeat(400));
        #[rustfmt::skip]
        let tasks = [
            ("Output a 3 to 6 word title for this chat, in the same language the chat used. Chat:\nuser: hi", true),
            ("Output a 3 to 6 word title for this chat, please", true),
            ("Output 1 to 3 short topic tags for this chat. JSON only: {\"tags\":[\"\"]}. Chat:\nuser: hi", true),
            ("Suggest 3 short follow up actions the user might want next. JSON only: {\"follow_ups\":[]}.", true),
            ("Continue the user partial input naturally, in their language. Input so far: hello", true),
            ("### Task:\nGenerate a concise, 3-5 word title with an emoji summarizing the chat history.", true),
            ("  ### Task:\r\nGenerate a concise, 3-5 word title", true),
            ("### Task:\nGenerate 1-3 broad tags categorizing the main themes of the chat history.", true),
            ("### Task:\nSuggest 3-5 relevant follow-up questions.", true),
            ("### Task:\nWrite xxxxxxxxxxxxxxxxxxxx search queries", true),
            ("### Task: write a haiku", false),
            ("What is my GPU?", false),
            ("What is my monitor resolution, GPU, and Windows OS version?", false),
            ("launch beamng", false),
            ("check the current date before replying", false),
            ("Search the web for the latest BeamNG.drive release version", false),
            ("Can you suggest 3 games with realistic graphics?", false),
            ("", false),
            (&long, false),
        ];
        for (text, task) in tasks {
            assert_eq!(is_owui_task_prompt(text), task, "{text}");
        }
    }
}
