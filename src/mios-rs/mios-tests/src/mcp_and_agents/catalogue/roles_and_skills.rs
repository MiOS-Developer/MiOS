// AI-hint: Tests of the agent roles as each agent CLI gets them, and of the skill packages Open WebUI gets.
// AI-related: tools/native/mios-gen/src/port/workspace_agents.rs, .agents/agents, .devcontainer/setup-devcontainer.sh, src/mios-rs/mios-runtime/src/port/mios_owui_install_skills.rs
use super::*;
use std::{collections::BTreeMap, fs};

const AGENT: &str = "usr/share/mios/ai/mios-workspace-agent.md";
const SYSTEM: &str = "usr/share/mios/ai/system.md";
const POINTER: &str = "Follow the MiOS workspace routing in `/usr/share/mios/ai/system.md`.";
const ROUTING: &str = "## MiOS workspace routing";
fn roles() -> Vec<&'static str> {
    files(r"^\.agents/agents/[^/]+\.md$")
}
fn stem(path: &str) -> &str {
    path.rsplit('/').next().unwrap().trim_end_matches(".md")
}
/// The frontmatter of an agent file, and its body. A list value is empty here.
fn fields(file: &str) -> (BTreeMap<&str, &str>, &str) {
    let (head, body) = file
        .strip_prefix("---\n")
        .unwrap()
        .split_once("\n---\n")
        .unwrap();
    let rows = head.lines().filter(|line| !line.starts_with(' '));
    (
        rows.map(|line| line.split_once(':').unwrap())
            .map(|(k, v)| (k, v.trim()))
            .collect(),
        body,
    )
}
/// The tree with the agent files that the shipped sources give.
fn rendered() -> Got<tempfile::TempDir> {
    let dir = tree(&[&roles()[..], &[AGENT, SYSTEM]].concat());
    let done = native("mios-gen")
        .args(["render-mios-workspace-agent.py", "--root"])
        .args([dir.path()])
        .ok()?;
    // Nine files for the workspace agent, one per role and the list of roles.
    has(
        &done,
        &[&format!(
            "{} MiOS agent assets projected",
            10 + roles().len()
        )],
    )?;
    Ok(dir)
}

const ROLES: &[Case] = &[
    (
        "the routing rules have one source and reach every agent",
        || {
            for source in roles().into_iter().chain([AGENT]) {
                lacks(text(source), &[ROUTING])?;
            }
            let rules = text(SYSTEM)
                .split_once(&format!("\n{ROUTING}\n"))
                .unwrap()
                .1;
            let rules = rules.split("\n## ").next().unwrap().trim();
            assert!(!rules.is_empty());
            let dir = rendered()?;
            let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
            let mut agents = vec![AGENT.to_owned() + ":.claude/agents/mios-workspace.md"];
            for path in roles() {
                agents.push(format!("{path}:.claude/agents/{}.md", stem(path)));
            }
            let mut pointed = 0;
            for (source, made) in agents.iter().map(|row| row.split_once(':').unwrap()) {
                let made = read(made);
                has(&made, &[&format!("Generated from {source}; do not edit.")])?;
                lacks(&made, &[POINTER])?;
                if text(source).contains(POINTER) {
                    pointed += 1;
                    has(&made, &[ROUTING, rules])?;
                }
            }
            assert!(pointed > 0);
            let list: Value = serde_json::from_str(&read(".agents/subagents.json"))?;
            for (path, row) in roles().iter().zip(list["subagents"].as_array().unwrap()) {
                let prompt = row["system_prompt"].as_str().unwrap();
                lacks(prompt, &[POINTER])?;
                if text(path).contains(POINTER) {
                    has(prompt, &[ROUTING, rules])?;
                }
            }
            Ok(())
        },
    ),
    (
        "each CLI gets the workspace agent in the form it accepts",
        || {
            let dir = rendered()?;
            let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
            let mark = format!("Generated from {AGENT}; do not edit.");
            let markdown = [
                ".agents/agents/mios-workspace/agent.md",
                ".claude/agents/mios-workspace.md",
                ".gemini/agents/mios-workspace.md",
                ".opencode/agents/mios-workspace.md",
                ".github/agents/mios-workspace.agent.md",
            ];
            for name in markdown {
                let file = read(name);
                has(&file, &[&mark])?;
                let (fields, _) = fields(&file);
                assert_eq!(fields["name"], "\"mios-workspace\"", "{name}");
                assert!(fields["description"].len() > 2, "{name}");
            }
            let toml = |name: &str| {
                let file = read(name);
                has(&file, &[&mark]).unwrap();
                file.parse::<toml::Table>().unwrap()
            };
            let codex = toml(".codex/agents/mios-workspace.toml");
            for key in ["name", "description", "developer_instructions"] {
                assert!(
                    codex[key].as_str().is_some_and(|text| !text.is_empty()),
                    "{key}"
                );
            }
            // This one refuses the whole file for a key it does not know, a name included.
            let vibe = toml(".vibe/agents/mios-workspace.toml");
            let known = words(
                "agent_type display_name description instructions system_prompt_id active_model \
                 enabled_tools disabled_tools enabled_skills disabled_skills skill_paths tools",
            );
            assert!(
                vibe.keys().all(|key| known.contains(&key.as_str())),
                "{vibe:?}"
            );
            assert!(vibe["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()));
            // The commands stay in the session the person sees.
            let agent = read(".opencode/agents/mios-workspace.md");
            assert_eq!(fields(&agent).0["mode"], "\"primary\"");
            for (name, agent, wanted, unwanted) in [
                (
                    "agent",
                    Some("\"mios-workspace\""),
                    &["$ARGUMENTS"][..],
                    &[][..],
                ),
                (
                    "agents",
                    None,
                    &["mios_agent_observe", "Do not start, stop, or refill"],
                    &["restore"],
                ),
            ] {
                let file = read(&format!(".opencode/commands/{name}.md"));
                let (fields, body) = fields(&file);
                assert_eq!(fields.get("agent").copied(), agent, "{name}");
                assert_eq!(
                    (fields["subagent"], fields["subtask"]),
                    ("false", "false"),
                    "{name}"
                );
                has(&file, &[&mark])?;
                has(body, wanted)?;
                lacks(&file, unwanted)?;
            }
            Ok(())
        },
    ),
    (
        "each role becomes an agent file and a row of the list",
        || {
            let dir = rendered()?;
            let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
            let list = read(".agents/subagents.json");
            assert_eq!(
                list,
                text(".agents/subagents.json"),
                "the tracked list is out of date"
            );
            let list: Value = serde_json::from_str(&list)?;
            let rows = list["subagents"].as_array().unwrap();
            let names: Vec<_> = roles().into_iter().map(stem).collect();
            assert_eq!(
                rows.iter().map(|row| &row["name"]).collect::<Vec<_>>(),
                names
            );
            for (path, row) in roles().into_iter().zip(rows) {
                let made = read(&format!(".claude/agents/{}.md", stem(path)));
                let (made, body) = fields(&made);
                let (source, title) = fields(text(path));
                // Its `tools` name another CLI's, and without the key this one grants its defaults.
                assert_eq!(
                    made.keys().copied().collect::<Vec<_>>(),
                    ["description", "model", "name"],
                    "{path}"
                );
                for key in ["description", "model", "name"] {
                    assert_eq!(made[key], format!("{:?}", source[key]), "{path} {key}");
                }
                has(
                    body,
                    &[title.lines().find(|line| line.starts_with("# ")).unwrap()],
                )?;
                assert_eq!(row["description"], source["description"], "{path}");
                assert_eq!(row["role"], source["role"], "{path}");
                for key in ["tools", "aliases"] {
                    let listed = text(path)
                        .split_once(&format!("\n{key}:\n"))
                        .map_or("", |rest| rest.1);
                    let listed: Vec<_> = listed
                        .lines()
                        .map_while(|line| line.strip_prefix("  - "))
                        .collect();
                    assert_eq!(row[key], json!(listed), "{path} {key}");
                }
            }
            Ok(())
        },
    ),
    (
        "the workflows become commands of both CLIs, byte for byte",
        || {
            let setup = ".devcontainer/setup-devcontainer.sh";
            let flows = files(r"^\.agents/workflows/[^/]+\.md$");
            assert!(!flows.is_empty());
            let dir = tree(&[&flows[..], &[setup]].concat());
            run("bash")
                .args([dir.path().join(setup)])
                .args(["--render-shims"])
                .ok()?;
            for flow in flows {
                for folder in [
                    ".agents/workflows",
                    ".claude/commands",
                    ".opencode/commands",
                ] {
                    let made = dir.path().join(format!("{folder}/{}.md", stem(flow)));
                    assert!(
                        fs::read(made)? == fs::read(repo().join(flow))?,
                        "{folder} {flow}"
                    );
                }
            }
            Ok(())
        },
    ),
];
#[test]
fn agent_roles() {
    table(ROLES);
}

/// The packages exported by a caller whose own settings hold `own`.
fn export(own: &str) -> Got<Done> {
    let dir = tempfile::tempdir()?;
    write(&dir.path().join("user.toml"), own);
    only_settings(miosd("mios-owui-install-skills"), dir.path())
        .args(["--export", "--root"])
        // It refuses a source below a link, and /root is one on Fedora's image systems.
        .args([repo().canonicalize()?])
        .done()
}
fn shipped_ids() -> Vec<String> {
    let policy = setting(&["owui", "skills"]);
    let prefix = policy["id_prefix"].as_str().unwrap();
    let names = policy["catalog"].as_array().unwrap().iter();
    names
        .map(|name| format!("{prefix}{}", name.as_str().unwrap()))
        .collect()
}
fn ids(packages: &Value) -> Vec<&str> {
    let rows = packages.as_array().unwrap().iter();
    rows.map(|row| row["id"].as_str().unwrap()).collect()
}

const SKILLS: &[Case] = &[
    (
        "every shipped skill is exported whole from the one tree that owns it",
        || {
            let policy = setting(&["owui", "skills"]);
            let trees: Vec<_> = policy["source_dirs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| &d.as_str().unwrap()[1..])
                .collect();
            assert_eq!(trees, [".agents/skills", "usr/share/mios/hermes/skills"]);
            let done = export("")?;
            assert_eq!(done.code, 0, "{}", done.err);
            let packages: Value = serde_json::from_str(&done.out)?;
            assert_eq!(ids(&packages), shipped_ids());
            let limit = policy["summary_characters"].as_integer().unwrap() as usize;
            for (package, slug) in packages
                .as_array()
                .unwrap()
                .iter()
                .zip(policy["catalog"].as_array().unwrap())
            {
                let slug = slug.as_str().unwrap();
                let summary = package["description"].as_str().unwrap().chars().count();
                assert!(summary > 0 && summary <= limit, "{slug}: {summary}");
                assert_eq!(package["is_active"], true, "{slug}");
                for body in ["files", "content"] {
                    assert!(
                        package["meta"].get(body).is_none(),
                        "{slug}: a summary carries its {body}"
                    );
                }
                let owners: Vec<_> = trees
                    .iter()
                    .filter(|tree| repo().join(tree).join(slug).is_dir())
                    .collect();
                let [owner] = owners[..] else {
                    return Err(format!("{slug} is in {} trees", owners.len()).into());
                };
                let mut made: Vec<_> = package["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|file| {
                        (
                            format!("{owner}/{slug}/{}", file["path"].as_str().unwrap()),
                            file["content"].as_str().unwrap(),
                        )
                    })
                    .collect();
                made.sort();
                let wanted: Vec<_> =
                    files(&format!("^{}/", regex::escape(&format!("{owner}/{slug}"))))
                        .into_iter()
                        .map(|path| (path.to_owned(), text(path)))
                        .collect();
                assert!(
                    !wanted.is_empty() && made == wanted,
                    "{slug}: {} files of {}",
                    made.len(),
                    wanted.len()
                );
            }
            // Merged skills keep a file per topic.
            let prefix = policy["id_prefix"].as_str().unwrap();
            for (id, topic) in [
                ("desktop-control", "linux"),
                ("desktop-control", "windows"),
                ("find-and-launch", "locate-and-examples"),
                ("dev-loop", "protocol"),
            ] {
                let files = packages.as_array().unwrap().iter();
                let mut files = files.filter(|row| row["id"] == format!("{prefix}{id}"));
                let files =
                    files.next().ok_or(format!("{id} is not exported"))?["files"].as_array();
                let path = format!("references/{topic}.md");
                assert!(
                    files.unwrap().iter().any(|file| file["path"] == path),
                    "{id} {topic}"
                );
            }
            Ok(())
        },
    ),
    (
        "a person's own settings decide for that person but never for root",
        || {
            let done = export("[owui.skills]\ncatalog = [\"foreign\"]\n")?;
            if run("id").args(["-u"]).ok()?.trim() == "0" {
                assert_eq!(ids(&serde_json::from_str(&done.out)?), shipped_ids());
            } else {
                assert_eq!((done.code, done.out.as_str()), (1, ""));
                has(&done.err, &["foreign"])?;
            }
            Ok(())
        },
    ),
    (
        "first boot installs the skills and the image build keeps their sources",
        || {
            has(
                text("usr/libexec/mios/mios-hermes-firstboot"),
                &[
                    "timeout 180 /usr/libexec/mios/mios-owui-install-skills --apply",
                    "reconcile read-only before retry",
                ],
            )?;
            has(text("Containerfile"), &["mios-gen source-stage"])?;
            let stage = text("tools/native/mios-gen/src/source_stage.rs");
            let left = stage
                .split_once("pub const PRESERVED_PREFIXES:")
                .unwrap()
                .1
                .split_once("];")
                .unwrap()
                .0;
            let left: Vec<_> = left
                .lines()
                .filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix("\","))
                .collect();
            assert!(left.contains(&"usr/local"));
            for tree in setting(&["owui", "skills", "source_dirs"])
                .as_array()
                .unwrap()
            {
                let tree = tree.as_str().unwrap();
                let skipped = left
                    .iter()
                    .find(|prefix| format!("{tree}/").starts_with(&format!("/{prefix}/")));
                assert_eq!(skipped, None, "source-stage leaves {tree} out");
            }
            Ok(())
        },
    ),
];
#[test]
fn skills() {
    table(SKILLS);
}
