// AI-hint: Tests of what the settings and the repo declare for the agent CLIs: roles, skills, catalog, bridge, code sandbox and directory lookup.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents.rs, src/mios-rs/mios-tests/src/support.rs
mod chat;
mod wrappers;

use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, error::Error, fs};

type Get<T> = Result<T, Box<dyn Error>>;

const SHIMS: [&str; 7] = [
    ".claude/agents/mios-workspace.md",
    ".claude/agents/worker.md",
    ".codex/agents/mios-workspace.toml",
    ".gemini/agents/mios-workspace.md",
    ".opencode/agents/mios-workspace.md",
    ".opencode/commands/agent.md",
    ".vibe/agents/mios-workspace.toml",
];

fn is_there(path: &str) -> bool {
    repo().join(path).exists()
}

/// A Markdown file that carries this name and a description in its front matter.
fn described(name: &str, path: &str) -> Check {
    let head = text(path)
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"));
    let (head, _) = head.ok_or_else(|| format!("{path}: no front matter"))?;
    let named = head.lines().any(|line| {
        line.strip_prefix("name: ")
            .is_some_and(|given| given.trim_matches('"') == name)
    });
    if !named || !head.contains("\ndescription:") {
        return Err(format!("{path}: no name or description").into());
    }
    Ok(())
}

/// What is wrong with the agent bridge's Quadlet in these settings.
fn bridge_problems(settings: &toml::Table) -> Vec<&'static str> {
    let at = |path: &[&str]| {
        path[1..]
            .iter()
            .try_fold(&settings[path[0]], |here, key| here.get(key))
    };
    let unit = |section: &str, key: &str| at(&["containers", "mios-agent-bridge", section, key]);
    let word = |section: &str, key: &str| {
        unit(section, key)
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
    };
    let (image, exec) = (word("Container", "Image"), word("Container", "Exec"));
    let volumes: Vec<_> = match unit("Container", "Volume") {
        Some(toml::Value::Array(rows)) => rows.iter().filter_map(toml::Value::as_str).collect(),
        one => one.and_then(toml::Value::as_str).into_iter().collect(),
    };
    let secret: Vec<_> = volumes
        .iter()
        .filter(|volume| volume.contains("credentials"))
        .collect();
    let baked = at(&["build", "bake", "core"])
        .and_then(toml::Value::as_array)
        .unwrap();
    let port = "MIOS_PORTS_AGENT_BRIDGE";
    let gateway = at(&["mcp", "gateway", "backends", "bridge"]).and_then(toml::Value::as_str);
    let on = at(&["quadlets", "enable", "mios-agent-bridge"]).and_then(toml::Value::as_bool);
    let rules = [
        (image.starts_with("localhost/"), "image is not local"),
        (
            baked.iter().any(|row| row.as_str() == Some(image)),
            "image is not baked",
        ),
        (
            !word("Container", "User").is_empty() && !word("Container", "Group").is_empty(),
            "runs as root",
        ),
        (word("Service", "Delegate") == "yes", "no Delegate"),
        (
            !secret.is_empty() && secret.iter().all(|volume| volume.ends_with(":ro,Z")),
            "credentials are writable",
        ),
        (at(&["ports", "agent_bridge"]).is_some(), "no port"),
        (exec.contains(port), "Exec ignores the port"),
        (
            unit("Container", "PublishPort").is_none() && !exec.contains("0.0.0.0"),
            "listens beyond loopback",
        ),
        (
            gateway.is_some_and(|url| url.contains(port)),
            "no gateway in front",
        ),
        (on == Some(true), "not enabled"),
    ];
    rules
        .iter()
        .filter(|rule| !rule.0)
        .map(|rule| rule.1)
        .collect()
}

const CASES: &[Case] = &[
    (
        "every agent role reaches the CLIs from its one source",
        || {
            let list: Value = serde_json::from_str(text(".agents/subagents.json"))?;
            has(
                list["$comment"].as_str().unwrap(),
                &["Generated from .agents/agents/"],
            )?;
            let mut names = BTreeSet::new();
            for agent in list["subagents"].as_array().unwrap() {
                let name = agent["name"].as_str().unwrap();
                for key in ["role", "description"] {
                    assert!(
                        agent[key].as_str().is_some_and(|text| !text.is_empty()),
                        "{name} {key}"
                    );
                }
                assert!(!agent["tools"].as_array().unwrap().is_empty(), "{name}");
                assert!(
                    agent["system_prompt"].as_str().unwrap().len() > 20,
                    "{name}"
                );
                described(name, &format!(".agents/agents/{name}.md"))?;
                has(
                    text(&format!(".claude/agents/{name}.md")),
                    &[&format!("name: \"{name}\"")],
                )?;
                names.insert(name);
            }
            let roles = [
                "orchestrator",
                "worker",
                "auditor",
                "reviewer",
                "challenger",
                "explorer",
                "publisher",
                "developer",
            ];
            assert!(names.is_superset(&BTreeSet::from(roles)), "{names:?}");
            Ok(())
        },
    ),
    (
        "commands, skills and the plugin have one owner each",
        || {
            for name in ["dev-loop", "pipeline", "artifacting", "agents"] {
                described(name, &format!(".agents/skills/{name}/SKILL.md"))?;
            }
            described("mios-workspace", ".github/agents/mios-workspace.agent.md")?;
            for name in ["dev-loop", "pipeline", "agents"] {
                let command: toml::Table =
                    text(&format!("commands/antigravity/{name}.toml")).parse()?;
                assert_eq!(command["command"]["name"].as_str(), Some(name));
                let workflow = command["command"]["workflow"].as_str().unwrap();
                assert!(repo().join(workflow).is_file(), "{workflow}");
            }
            has(
                text(".agents/skills/agents/SKILL.md"),
                &["pipeline-auditor", "pipeline-worker", "mios-dev"],
            )?;
            // The plugin's procedures and gates live in the pipeline skill.
            let gates = [
                "phase-registry",
                "ratchet-direction",
                "credential-literals",
                "version-literals-ssot",
                "signature-policy",
                "ci-suites.py --check",
                "sync-generated.sh",
                "artifacting",
            ];
            has(text(".agents/skills/pipeline/SKILL.md"), &gates)?;
            let plugin: Value =
                serde_json::from_str(text(".agents/plugins/mios-cicd/plugin.json"))?;
            assert_eq!(plugin["name"], "mios-cicd");
            assert!(is_there(".agents/plugins/mios-cicd/rules/AGENTS.md"));
            for copy in ["commands/agy", ".agents/plugins/mios-cicd/skills"] {
                assert!(!is_there(copy), "{copy}");
            }
            for copy in ["agy-pipeline", "agy-subagents", "goal", "dev-loop"] {
                assert!(
                    !is_there(&format!(".github/agents/{copy}.agent.md")),
                    "{copy}"
                );
            }
            Ok(())
        },
    ),
    (
        "the per-CLI role files are generated and ignored, their sources are not",
        || {
            let dir = tree(&[".gitignore"]);
            let git = |args: &[&str]| {
                run("git")
                    .args(["-C", dir.path().to_str().unwrap()])
                    .args(args)
                    .done()
            };
            assert_eq!(git(&["init", "-q"])?.code, 0);
            let kept = [
                ".claude/settings.json",
                ".github/agents/mios-workspace.agent.md",
                ".agents/subagents.json",
            ];
            for (path, code) in SHIMS
                .map(|path| (path, 0))
                .into_iter()
                .chain(kept.map(|path| (path, 1)))
            {
                assert_eq!(
                    git(&["check-ignore", "--no-index", "-q", path])?.code,
                    code,
                    "{path}"
                );
            }
            let recipe =
                "\ndev-setup:\n    ./tools/lib/native.sh mios-gen render-mios-workspace-agent.py\n";
            has(text("Justfile"), &[recipe])?;
            // This budget is exempt from the ratchet gate, so what the fold saved is held here.
            let budget = setting(&[
                "legibility",
                "file_budget",
                "domains",
                "harness",
                "max_files",
            ]);
            assert!(budget.as_integer().unwrap() <= 112, "{budget}");
            Ok(())
        },
    ),
    (
        "the native CLIs are pinned, credential-free and in every list",
        || {
            let tools = setting(&["agent_cli", "tools"]).as_array().unwrap();
            let tool = |name: &str| {
                tools
                    .iter()
                    .find(|row| row["name"].as_str() == Some(name))
                    .unwrap()
            };
            let grok = &tool("grok")["env"];
            assert_eq!(grok["GROK_DISABLE_AUTOUPDATER"].as_str(), Some("1"));
            let prefix = setting(&["agent_cli", "linux_prefix"]).as_str().unwrap();
            let version = setting(&["agent_cli", "native_assets", "grok", "version"])
                .as_str()
                .unwrap();
            assert_eq!(
                grok["GROK_AGENT_HOST_RUNTIME_DIR"].as_str(),
                Some(&*format!("{prefix}/native/grok-{version}/runtime"))
            );
            let sum = Regex::new("^[0-9a-f]{64}$")?;
            for name in ["grok", "cursor-agent"] {
                let row = tool(name);
                assert_eq!(
                    (row["kind"].as_str(), row["mcp"].as_bool()),
                    (Some("native"), Some(true)),
                    "{name}"
                );
                assert!(
                    row["required_credentials"].as_array().unwrap().is_empty(),
                    "{name}"
                );
                lacks(&row["launch_template"].to_string(), &["worker"])?;
                for arch in ["x86_64", "aarch64"] {
                    let asset = setting(&["agent_cli", "native_assets", name, arch]);
                    assert!(
                        sum.is_match(asset["sha256"].as_str().unwrap()),
                        "{name} {arch}"
                    );
                    assert!(
                        asset["url"].as_str().unwrap().starts_with("https://"),
                        "{name} {arch}"
                    );
                }
                assert_eq!(
                    setting(&["ide", "agents", "recipes", name, "method"]).as_str(),
                    Some("image")
                );
                let terminal = setting(&["ide", "extensions", "terminal_only"])
                    .as_array()
                    .unwrap();
                assert!(
                    terminal
                        .iter()
                        .any(|row| row["agent"].as_str() == Some(name)),
                    "{name}"
                );
                let prompt = setting(&["mcp", "tmux", "workspace", "head", "prompt_args", name]);
                assert_eq!(prompt, &toml::Value::from(vec!["{prompt}"]), "{name}");
            }
            has(
                text("usr/libexec/mios/mios-dev-agents"),
                &[
                    "--agent-cli --install\nelse",
                    "--agent-cli --ensure-native-releases",
                ],
            )
        },
    ),
    ("the retired CLI is gone from every selector", || {
        let word = Regex::new(r"(?i)\bjules\b")?;
        assert!(word.is_match("launch_template = \"jules remote new --repo {repo}\""));
        assert!(!word.is_match("claude -p {task}"));
        assert!(!setting(&["agent_cli", "tools"])
            .as_array()
            .unwrap()
            .is_empty());
        for table in ["agent_cli", "ide"] {
            assert!(!word.is_match(&setting(&[table]).to_string()), "[{table}]");
        }
        for path in [
            "usr/share/mios/names.generated.txt",
            "automation/lib/globals.sh",
            "automation/lib/globals.ps1",
            "tools/native/mios-agent-relay/src/front/argv.rs",
            "usr/libexec/mios/mios-dev-agents",
            "usr/libexec/mios/mios-workspace-guard",
            "usr/share/mios/configurator/mios.html",
            "usr/share/mios/tmux/mios-theme.tmux.conf",
            "usr/share/mios/reference/env-baseline.txt",
            "usr/share/mios/reference/namespace-census.tsv",
            "tests/golden/userenv-projection.snap",
        ] {
            assert!(!word.is_match(text(path)), "{path}");
        }
        Ok(())
    }),
    (
        "the agent bridge is a baked, unprivileged Quadlet behind the gateway",
        || {
            assert_eq!(bridge_problems(settings()), [""; 0]);
            let ports = setting(&["ports"]).as_table().unwrap();
            let same = ports
                .iter()
                .filter(|(_, port)| **port == ports["agent_bridge"]);
            assert_eq!(
                same.map(|(name, _)| name).collect::<Vec<_>>(),
                ["agent_bridge"]
            );
            let container = ["containers", "mios-agent-bridge", "Container"];
            for (table, key, value, problem) in [
                (
                    &container[..],
                    "Volume",
                    Some("/x/credentials:/credentials"),
                    "credentials are writable",
                ),
                (
                    &container,
                    "PublishPort",
                    Some("0.0.0.0:1:1"),
                    "listens beyond loopback",
                ),
                (
                    &["containers", "mios-agent-bridge", "Service"],
                    "Delegate",
                    None,
                    "no Delegate",
                ),
                (&["ports"], "agent_bridge", None, "no port"),
                (
                    &["mcp", "gateway", "backends"],
                    "bridge",
                    None,
                    "no gateway in front",
                ),
                (&["build", "bake"], "core", Some(""), "image is not baked"),
            ] {
                let mut broken = settings().clone();
                let first = broken[table[0]].as_table_mut().unwrap();
                let there = table[1..]
                    .iter()
                    .fold(first, |here, key| here[*key].as_table_mut().unwrap());
                match value {
                    Some("") => drop(there.insert(key.into(), toml::Value::Array(vec![]))),
                    Some(value) => drop(there.insert(key.into(), value.into())),
                    None => drop(there.remove(key)),
                }
                assert_eq!(bridge_problems(&broken), [problem], "{key}");
            }
            Ok(())
        },
    ),
    (
        "agent code runs in a microVM where there is KVM, else in crun",
        || {
            assert!(
                !is_there("usr/libexec/mios/virt/microvm_sandbox.py"),
                "the simulated microVM"
            );
            assert_eq!(setting(&["sandbox", "runtime"]).as_str(), Some("auto"));
            assert_eq!(
                setting(&["sandbox", "kvm_device"]).as_str(),
                Some("/dev/kvm")
            );
            let session = |args: &[&str], want: &str, kvm: &str| {
                let run = run("bash")
                    .args(["usr/libexec/mios/mios-coderun-session"])
                    .args(args);
                let run = run
                    .env("MIOS_TOML_ROOT", repo())
                    .env("MIOS_NATIVE_BIN_DIR", "");
                run.env("MIOS_CODERUN_KVM_DEVICE", kvm)
                    .env("MIOS_CODERUN_RUNTIME", want)
            };
            // /dev/null is a character device this account may read and write, like /dev/kvm.
            let (kvm, none) = ("/dev/null", "/nonexistent/kvm");
            for (want, device, runs, warns) in [
                ("", none, "crun", false),
                ("", kvm, "krun", false),
                ("crun", kvm, "crun", true),
            ] {
                let done = session(&["runtime"], want, device).done()?;
                assert_eq!(
                    (done.code, done.out.trim()),
                    (0, runs),
                    "{want} {device} {}",
                    done.err
                );
                assert_eq!(
                    done.err.contains("runtime=crun forced"),
                    warns,
                    "{}",
                    done.err
                );
            }
            let done = session(&["runtime"], "krun", none).done()?;
            assert!(done.code != 0 && done.out.is_empty(), "{done:?}");
            has(&done.err, &["refusing"])?;

            // A session's own unit carries the choice; the broker's start, refused here, is when it is ready.
            for (device, runs) in [(none, "crun"), (kvm, "krun")] {
                let dir = tempfile::tempdir()?;
                let bin = dir.path().join("bin");
                stand_in(&bin, "systemctl", "#!/bin/sh\n[ \"$2\" != is-active ]\n");
                stand_in(&bin, "systemd-run", "#!/bin/sh\ncat \"$XDG_RUNTIME_DIR\"/containers/systemd/*/50-mios-session.conf > \"$0.seen\"\nexit 1\n");
                let run = session(&["start", "one"], "", device).path_first(&bin);
                let run = run
                    .env("XDG_RUNTIME_DIR", dir.path())
                    .env("MIOS_CODERUN_WORKSPACE_ROOT", dir.path().join("work"));
                let done = run
                    .env("MIOS_CODERUN_SNAPSHOTS_ROOT", dir.path().join("snapshots"))
                    .done()?;
                let unit = fs::read_to_string(bin.join("systemd-run.seen"))
                    .map_err(|e| format!("{e} {done:?}"))?;
                assert_eq!(
                    unit_values(&unit, "Container", "GlobalArgs"),
                    [format!("--runtime={runs}")]
                );
            }
            Ok(())
        },
    ),
    (
        "a directory lookup answers with the database's rows",
        || {
            let dir = tempfile::tempdir()?;
            let row = json!({"path": "/usr/share/mios/mios.toml", "parent": "/usr/share/mios", "basename": "mios.toml", "kind": "file",
            "size": 1, "ext": ".toml", "summary": "[identity]", "root_label": "mios-vendor"});
            for rows in [json!([row]), json!([])] {
                let database = stand_in(
                    dir.path(),
                    "mios-db",
                    &format!("#!/bin/sh\ncat > /dev/null\necho '{rows}'\n"),
                );
                let run =
                    miosd("mios-directory-lookup").args(["mios.toml", "--limit", "2", "--json"]);
                let found: Value =
                    serde_json::from_str(&run.env("MIOS_DIRECTORY_LOOKUP_DB", database).ok()?)?;
                let hits = found["hits"].as_array().unwrap();
                assert_eq!(hits.len(), rows.as_array().unwrap().len());
                assert!(
                    hits.iter().all(|hit| hit["root_label"] == "mios-vendor"),
                    "{found}"
                );
            }
            Ok(())
        },
    ),
];

#[test]
fn clis() {
    table(CASES);
}
