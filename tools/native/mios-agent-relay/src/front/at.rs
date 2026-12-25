// AI-hint: `@ PROMPT` asks MiOS AI, never a mios verb; `@AGENT PROMPT` hands the prompt to a third-party agent of [agent_cli].tools.
// AI-related: usr/bin/@, etc/profile.d/50-mios.sh, tools/native/mios-agent-relay/src/front/verbs.rs, usr/share/mios/mios.toml [agent_cli]
use super::common::{config, env, replace, text, JsonExt};
use mios_runtime::support::Json;
use std::{
    io::{IsTerminal, Read},
    process::Command,
};

/// The shell rewrites "@name prompt" (no space after @) to `@ --agent=name prompt`.
const AGENT_FLAG: &str = "--agent=";

/// Whether [agent_cli].tools has NAME and it is not MiOS's own. Settings that do not read name no agent.
fn third_party(settings: &Json, name: &str) -> bool {
    let Some(table) = settings.get("agent_cli") else {
        return false;
    };
    table.get("enabled").is_none_or(Json::truthy)
        && table.list("tools").iter().any(|row| {
            let own = row.get("system_owned").is_some_and(Json::truthy);
            !own && !name.is_empty() && row.s("name").to_lowercase() == name
        })
}

/// What `mios` is asked. Only a name typed against the @ reaches an agent: "@ Claude Shannon ..." is a question.
fn route(prompt: &str, agent: &str, is_agent: impl Fn(&str) -> bool) -> Vec<String> {
    let (prompt, agent) = (prompt.trim(), agent.trim());
    let name = agent.to_lowercase();
    let filled = |words: [&str; 2]| {
        words
            .map(str::to_owned)
            .into_iter()
            .filter(|w| !w.is_empty())
    };
    if is_agent(&name) {
        return std::iter::once("agent".into())
            .chain(filled([&name, prompt]))
            .collect();
    }
    // --no-tools first keeps a prompt such as "status" from being read as a verb.
    let question: Vec<_> = filled([agent, prompt]).collect();
    vec!["--no-tools".into(), question.join(" ")]
}

pub fn main(args: &[String]) -> i32 {
    let mut words = args.get(1..).unwrap_or_default();
    let named = words.first().and_then(|word| word.strip_prefix(AGENT_FLAG));
    if named.is_some() {
        words = &words[1..];
    }
    let agent = named.unwrap_or_default();
    let mut prompt = words.join(" ").trim().to_owned();
    if prompt.is_empty() && agent.is_empty() {
        let mut typed = Vec::new();
        let mut input = std::io::stdin();
        if !input.is_terminal() {
            if let Err(error) = input.read_to_end(&mut typed) {
                eprintln!("@: {error}");
                return 1;
            }
        }
        prompt = text(&typed).trim().to_owned();
        if prompt.is_empty() {
            eprintln!("@: empty prompt. Usage: @ <prompt>  |  @<agent> <prompt>  |  echo Q | @");
            return 2;
        }
    }
    let is_agent = |name: &str| config().is_ok_and(|settings| third_party(&settings, name));
    let mios = env("MIOS_AT_MIOS_BIN").unwrap_or_else(|| "/usr/bin/mios".into());
    let error = replace(Command::new(&mios).args(route(&prompt, agent, is_agent)));
    eprintln!("@: {mios}: {error}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_third_party_name_typed_against_the_at_reaches_an_agent() {
        let rows = "[[agent_cli.tools]]\nname = 'Coder'\n[[agent_cli.tools]]\nname = 'ours'\nsystem_owned = true\n[[agent_cli.tools]]\nname = ''\n";
        let settings = |head: &str| {
            let table: toml::Value = toml::from_str(&format!("{head}{rows}")).unwrap();
            super::super::common::from_toml(&table)
        };
        let on = settings("");
        for (prompt, agent, asked) in [
            (
                "fix  this ",
                " CODER ",
                &["agent", "coder", "fix  this"][..],
            ),
            ("", "coder", &["agent", "coder"]),
            ("coder fix this", "", &["--no-tools", "coder fix this"]),
            ("there", "Ours", &["--no-tools", "Ours there"]),
            ("there", "hello", &["--no-tools", "hello there"]),
            ("status", "", &["--no-tools", "status"]),
            ("", " ", &["--no-tools", ""]),
        ] {
            let sent = route(prompt, agent, |name| third_party(&on, name));
            assert_eq!(sent, asked, "{agent:?} {prompt:?}");
        }
        for (head, named) in [
            ("[agent_cli]\nenabled = true\n", true),
            ("[agent_cli]\nenabled = false\n", false),
        ] {
            assert_eq!(third_party(&settings(head), "coder"), named, "{head}");
        }
    }
}
