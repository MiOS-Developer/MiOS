// AI-hint: Generators ported from Python that keep their own flags: `mios-gen NAME ARGS`, NAME being the script's base name.
// AI-related: tools/native/mios-gen/src/main.rs, tools/native/mios-gen/src/port/support.rs
mod agent_mtls;
mod android_themes;
mod dev_refresh;
mod glyphs;
mod ios_themes;
mod png;
mod server_routes;
pub mod support;
mod workspace_agents;

/// A generator with its own flags, output and exit status.
pub type Tool = (&'static str, fn(&[String]) -> i32);

const TOOLS: &[&[Tool]] = &[
    agent_mtls::TOOLS,
    android_themes::TOOLS,
    dev_refresh::TOOLS,
    glyphs::TOOLS,
    ios_themes::TOOLS,
    server_routes::TOOLS,
    workspace_agents::TOOLS,
];

pub fn tool(name: &str) -> Option<Tool> {
    TOOLS
        .iter()
        .flat_map(|t| t.iter())
        .copied()
        .find(|t| t.0 == name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_name_is_unique() {
        let mut names: Vec<_> = super::TOOLS
            .iter()
            .flat_map(|t| t.iter())
            .map(|t| t.0)
            .collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total, "two modules answer to one name");
    }
}
