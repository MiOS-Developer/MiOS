// AI-hint: Tests of the MCP server: its catalogue of agent CLIs, what an agent launch needs, the settings it gives clients, and the ports and programs of mios-mcp.service.
// AI-related: tools/native/mios-agent-relay/src/front/entry.rs, usr/libexec/mios/mcp-server-runner, tools/native/mios-mcp-runner/src/plan.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::{
    error::Error,
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use toml::{Table, Value};

const VENDOR: &str = "usr/share/mios/mios.toml";
const RUNNER: &str = "usr/libexec/mios/mcp-server-runner";

/// Where tools/lib/native.sh finds a program, for a caller that needs it under another name.
fn built(program: &str) -> Result<String, Box<dyn Error>> {
    let script = "exec() { printf %s \"$1\"; exit; }; . tools/lib/native.sh \"$0\"";
    run("bash").args(["-c", script, program]).ok()
}

/// The shipped settings with this file as the only layer above them.
fn layers(run: Run, host: &Path) -> Run {
    run.env("MIOS_VENDOR_TOML", repo().join(VENDOR))
        .env("MIOS_VENDOR_TOML_D", "/nonexistent")
        .env("MIOS_HOST_TOML", host)
        .env("MIOS_HOST_TOML_D", "/nonexistent")
        .env("MIOS_USER_TOML", "/nonexistent")
        .env("MIOS_USER_TOML_D", "/nonexistent")
}

fn tools() -> &'static [Value] {
    setting(&["agent_cli", "tools"]).as_array().unwrap()
}
fn tool(name: &str) -> &'static Table {
    let row = tools()
        .iter()
        .find(|row| row["name"].as_str() == Some(name));
    row.unwrap_or_else(|| panic!("no agent {name}"))
        .as_table()
        .unwrap()
}

/// The server under its own name in a private home, with stand-ins beside it for the programs it calls.
struct Server {
    dir: tempfile::TempDir,
}
/// How one `--launch-agent` ended and what it started.
struct Launched {
    done: Done,
    probes: usize,
    projections: usize,
    /// The words of each start of the agent, tabs between them.
    launches: Vec<String>,
}
impl Launched {
    /// Exit code, probes, client projections, agent starts.
    fn summary(&self) -> (i32, usize, usize, usize) {
        (
            self.done.code,
            self.probes,
            self.projections,
            self.launches.len(),
        )
    }
}

impl Server {
    fn new() -> Result<Server, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join("bin"))?;
        fs::create_dir(dir.path().join("home"))?;
        symlink(
            built("mios-agent-relay")?,
            dir.path().join("bin/mios-mcp-server"),
        )?;
        Ok(Server { dir })
    }
    fn at(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }
    /// A stand-in that adds its name and words to the log first; `$BASE` is this server's folder.
    fn logged(&self, path: &str, script: &str) {
        let log = "{ printf %s \"${0##*/}\"; [ $# = 0 ] || printf '\\t%s' \"$@\"; echo; } >>\"$BASE/log\"";
        let base = self.dir.path().display();
        let script = format!("#!/bin/sh\nBASE='{base}'\n{log}\n{script}\n");
        stand_in(self.dir.path(), path, &script);
    }
    fn run(&self, words: &[&str]) -> Run {
        layers(run(self.at("bin/mios-mcp-server")), &self.at("host.toml"))
            .args(words)
            .env("HOME", self.at("home"))
            .dir(&self.at("home"))
    }
    /// Launches an agent whose inference check runs PROBE; an empty PROBE cannot be started.
    fn launch(
        &self,
        tool: &Table,
        words: &[&str],
        (probe, seconds): (&str, i64),
        set: impl Fn(Run) -> Run,
    ) -> Result<Launched, Box<dyn Error>> {
        let name = tool["name"].as_str().unwrap();
        let mut host = Table::new();
        let mut put = |path: &[&str], value: Value| {
            let (last, above) = path.split_last().unwrap();
            let table = above.iter().fold(&mut host, |table, key| {
                let next = table.entry(*key).or_insert_with(|| Table::new().into());
                next.as_table_mut().unwrap()
            });
            table.insert((*last).into(), value);
        };
        let path = |name: &str| Value::from(self.at(name).display().to_string());
        put(&["agent_cli", "linux_prefix"], path("prefix"));
        put(&["agent_cli", "tools"], vec![tool.clone()].into());
        put(&["mcp", "tmux", "timeout_s"], seconds.into());
        put(
            &["mcp", "tmux", "workspace", "worktrees", "root"],
            path("worktrees"),
        );
        write(&self.at("host.toml"), &toml::to_string(&host)?);

        let folder = match tool["kind"].as_str().unwrap() {
            "native" => "native",
            "npm" => "npm/bin",
            _ => "bin",
        };
        self.logged(
            &format!("prefix/{folder}/{name}"),
            "env >\"$BASE/agent.env\"",
        );
        self.logged("bin/mios-gen", "");
        if probe.is_empty() {
            let broken = "#!/nonexistent/private-value\n";
            stand_in(self.dir.path(), "bin/mios-ai-config", broken);
        } else {
            let check = format!(
                "cat >\"$BASE/stdin\"\n[ \"$3\" = --probe-inference ] || exec cat \"$BASE/stdin\"\n\
                 echo private-value; echo private-value >&2\n{probe}"
            );
            self.logged("bin/mios-ai-config", &check);
        }
        let _ = fs::remove_file(self.at("log"));
        let words: Vec<&str> = ["--launch-agent", name]
            .iter()
            .chain(words)
            .copied()
            .collect();
        let done = set(self.run(&words)).done()?;
        let log = fs::read_to_string(self.at("log")).unwrap_or_default();
        let count = |word: &str| log.lines().filter(|line| line.contains(word)).count();
        let own = log.lines().filter_map(|line| line.strip_prefix(name));
        let own = own.map(|words| words.trim_start_matches('\t').to_owned());
        // The projection asks an installed opencode for its version; that is no launch.
        let launches: Vec<String> = own
            .filter(|words| name != "opencode" || words != "--version")
            .collect();
        let projections = count("--opencode-stdin");
        assert!(
            projections > 0 || count("mios-gen") == 0,
            "a projection was started\n{log}"
        );
        Ok(Launched {
            done,
            probes: count("--probe-inference"),
            projections,
            launches,
        })
    }
}

fn agent(backend: impl Into<Value>) -> Table {
    let mut row = toml::toml! { name = "local-agent"
    kind = "native" };
    row.insert("runtime_backend".into(), backend.into());
    row
}

fn toml_file(path: &Path) -> Result<Table, Box<dyn Error>> {
    Ok(fs::read_to_string(path)?.parse()?)
}

/// The file of the terminal client whose settings depend on its model provider.
fn terminal_client() -> (&'static Value, &'static str) {
    let client = setting(&["agent_cli", "interaction", "clients", "codex"]);
    (client, client["path"].as_str().unwrap())
}

/// `mcp-server-runner` in a tree of its own: a stand-in server, a stand-in resolver and no custom entrypoint.
struct Runner {
    dir: tempfile::TempDir,
}
impl Runner {
    fn new() -> Runner {
        let dir = tree(&[RUNNER, "usr/lib/mios/paths.sh"]);
        let at = |name: &str| dir.path().join(name).display().to_string();
        let mut script = text(RUNNER).to_owned();
        for (from, to) in [
            ("/usr/libexec/mios/mios-resolver", at("bin/resolver")),
            ("/usr/libexec/mios/mios-mcp-server", at("bin/tool")),
            ("/srv/ai/mcp", at("custom")),
        ] {
            assert!(script.contains(from), "the runner no longer names {from}");
            script = script.replace(from, &to);
        }
        write(&dir.path().join(RUNNER), &script);
        let show = "#!/bin/sh\nprintf '%s' \"ARGV[${0##*/}]\"; [ $# = 0 ] || printf '[%s]' \"$@\"\n\
            echo; echo \"http=$MIOS_MCP_HTTP ep=$MIOS_AI_ENDPOINT port=$MIOS_PORTS_MCP cwd=$PWD\"\n";
        for name in ["podman", "tool", "mios-mcp-runner"] {
            stand_in(dir.path(), &format!("bin/{name}"), show);
        }
        stand_in(dir.path(), "bin/logger", "#!/bin/sh\n");
        Runner { dir }
    }
    fn environment(&self, run: Run, env: &[(&str, &str)]) -> Run {
        let run = run
            .path_first(&self.dir.path().join("bin"))
            .dir(self.dir.path())
            .env("MIOS_MCP_DIR", self.dir.path().join("custom"))
            .env("MIOS_MCP_LOG_DIR", self.dir.path().join("log"));
        env.iter()
            .fold(run, |run, (name, value)| run.env(name, value))
    }
    fn run(&self, words: &[&str], env: &[(&str, &str)]) -> Run {
        let script = run("bash").args([self.dir.path().join(RUNNER)]).args(words);
        self.environment(script, env)
    }
}

const GIVEN: [(&str, &str); 2] = [
    ("MIOS_AI_ENDPOINT", "http://x/v1"),
    ("MIOS_PORTS_MCP", "8765"),
];

/// Every MIOS_ port name these lines give a number.
fn port_literals<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let port = regex::Regex::new(r#"^"?MIOS_\w*PORT\w*=\d"#).unwrap();
    lines
        .into_iter()
        .filter(|line| port.is_match(line))
        .collect()
}

const CASES: &[Case] = &[
    ("the shipped agent CLIs are declared in full", || {
        let rule = setting(&["agent_cli", "branch_rule"]).as_str().unwrap();
        assert!(setting(&["agent_cli", "enabled"]).as_bool().unwrap());
        assert_eq!(rule, "^cloud/[a-zA-Z0-9._-]+$");
        let experimental = |name: &str| tool(name)["experimental"].as_bool().unwrap();
        for name in ["claude", "claude-cloud", "codex", "gemini", "copilot", "opencode", "agy", "aider", "gh-agent-task"] {
            assert!(!experimental(name), "{name}");
        }
        assert!(experimental("codex-cloud"));
        let credential = regex::Regex::new("^[A-Z][A-Z0-9_]*$")?;
        let mut hosted = 0;
        for row in tools() {
            let name = row["name"].as_str().unwrap();
            let kind = row["kind"].as_str().unwrap();
            assert!(["npm", "native", "python", "cloud"].contains(&kind), "{name}");
            assert!(row["launch_template"].is_str() && row["experimental"].is_bool(), "{name}");
            for named in row["required_credentials"].as_array().unwrap() {
                let named = named.as_str().unwrap();
                assert!(credential.is_match(named) && !named.contains("SECRET"), "{name}: {named}");
            }
            let own = |key: &str| row.get(key).is_some();
            if kind == "cloud" {
                hosted += 1;
                assert_eq!(row["branch_rule"].as_str(), Some(rule), "{name}");
            } else {
                assert!(!own("status_template") && !own("result_template"), "{name}: only a cloud task has these");
            }
        }
        assert!(hosted > 0);
        for (name, wanted) in [
            ("codex-cloud", &["--env"][..]),
            ("gh-agent-task", &["-b", "-R"]),
            ("gemini", &["--approval-mode default"]),
        ] {
            has(tool(name)["launch_template"].as_str().unwrap(), wanted)?;
        }
        let skills = setting(&["agent_cli", "skills"]);
        let source = toml::toml! { repo = "-dev-loop"
        path = "skills" };
        assert!(skills["repo_trees"].as_array().unwrap().contains(&source.into()));
        for target in [".agents/skills", ".claude/skills"] {
            assert!(skills["targets"].as_array().unwrap().contains(&target.into()), "{target}");
        }
        Ok(())
    }),
    ("the program lists the shipped catalogue and refuses an unsafe one", || {
        let server = Server::new()?;
        let done = server.run(&["--agent-cli"]).done()?;
        // It also exits 1 while any of them is not installed.
        assert_eq!(done.err, "");
        let listed: serde_json::Value = serde_json::from_str(&done.out)?;
        let listed = listed["agents"].as_array().unwrap().iter().map(|row| row["name"].as_str());
        assert!(listed.eq(tools().iter().map(|row| row["name"].as_str())), "{}", done.out);
        write(
            &server.at("host.toml"),
            "[agent_cli]\ntools = [{ name = \"claude\", kind = \"npm\", launch_template = \"claude -p {task} --dangerously-skip-permissions\" }]\n",
        );
        let why = "Unsafe permission bypass flag '--dangerously-skip-permissions'";
        server.run(&["--agent-cli"]).refused(why).map(drop)
    }),
    ("a cloud agent is installed when the program of its template is", || {
        let server = Server::new()?;
        let words = tool("gh-agent-task")["launch_template"].as_str().unwrap();
        assert!(words.starts_with("gh "));
        stand_in(server.dir.path(), "path/gh", "#!/bin/sh\n");
        for (path, installed) in [("path", true), ("empty", false)] {
            let seen = server.run(&["--monitor-request"]).env("PATH", server.at(path)).ok()?;
            let seen: serde_json::Value = serde_json::from_str(&seen)?;
            let mut rows = seen["agents"].as_array().unwrap().iter();
            let row = rows.find(|row| row["name"] == "gh-agent-task").unwrap();
            assert_eq!(row["installed"], installed, "{path}");
        }
        Ok(())
    }),
    ("local sessions get the engine's context and no agents of their own; other providers keep theirs", || {
        let (client, path) = terminal_client();
        let allocated = setting(&["llamacpp", "heavy_context"]);
        assert_eq!(&client["provider_values"]["mios"]["model_context_window"], allocated);
        let dir = tempfile::tempdir()?;
        let host = dir.path().join("host.toml");
        let project = |home: &Path| {
            let words = ["render-agent-interaction", "--runtime", "--root"];
            let run = native("mios-gen").args(words).args([repo(), Path::new("--home"), home]);
            layers(run, &host).ok()
        };
        // provider in the file, whether MiOS serves it
        for (provider, local) in [("", true), ("mios", true), ("hosted", false)] {
            let home = dir.path().join(format!("home-{provider}"));
            let file = home.join(path);
            if provider.is_empty() {
                fs::create_dir(&home)?;
            } else {
                write(
                    &file,
                    &format!(
                        "model_provider = \"{provider}\"\nmodel_context_window = 4096\n[agents]\nenabled = true\n\
                         [agents.reviewer]\ndescription = \"Operator role\"\n[mcp_servers.operator]\ncommand = \"/operator/tool\"\n"
                    ),
                );
            }
            project(&home)?;
            let data = toml_file(&file)?;
            let context = if local { allocated.clone() } else { 4096.into() };
            assert_eq!(data["model_context_window"], context, "{provider}");
            assert_eq!(data["agents"]["enabled"].as_bool(), Some(!local), "{provider}");
            let named = data.get("model_provider").and_then(Value::as_str);
            assert_eq!(named.unwrap_or_default(), provider);
            let own = data["mcp_servers"]["mios-control"].as_table().unwrap();
            assert_eq!(own["required"].as_bool(), Some(true), "{provider}");
            assert!(!own.contains_key("enabled_tools") && !own.contains_key("disabled_tools"));
            if !provider.is_empty() {
                assert_eq!(data["agents"]["reviewer"]["description"].as_str(), Some("Operator role"));
                assert_eq!(data["mcp_servers"]["operator"]["command"].as_str(), Some("/operator/tool"));
            }
            let before = fs::read(&file)?;
            project(&home)?;
            assert_eq!(fs::read(&file)?, before, "{provider}: a second run changed the file");
        }
        write(
            &host,
            "[agent_cli.interaction.clients.codex.provider_values.mios]\nmodel_context_window = 49152\nagents.enabled = true\n",
        );
        let home = dir.path().join("home-mios");
        project(&home)?;
        let data = toml_file(&home.join(path))?;
        assert_eq!(data["model_context_window"].as_integer(), Some(49152));
        assert_eq!(data["agents"]["enabled"].as_bool(), Some(true));
        Ok(())
    }),
    ("a client waits for the MiOS tool server as the settings say; its other servers stay", || {
        let (client, path) = terminal_client();
        let server = Server::new()?;
        symlink(built("mios-gen")?, server.at("bin/mios-gen"))?;
        stand_in(server.dir.path(), "bin/mios-ai-config", "#!/bin/sh\nexec cat\n");
        let file = server.at("home").join(path);
        write(
            &file,
            "model_provider = \"operator\"\nmodel = \"operator-model\"\n[mcp_servers.operator-service]\n\
             command = \"/operator/tool\"\nrequired = false\nstartup_timeout_sec = 2\n",
        );
        let shipped = &client["values"]["mcp_servers"]["mios-control"];
        assert_eq!(shipped["required"].as_bool(), Some(true));
        let operator = toml::toml! { required = false
        startup_timeout_sec = 17 };
        for (row, policy) in [("shipped", shipped), ("operator", &operator.into())] {
            if row == "operator" {
                let table = "[agent_cli.interaction.clients.codex.values.mcp_servers.mios-control]";
                write(&server.at("host.toml"), &format!("{table}\n{}", toml::to_string(policy)?));
            }
            server.run(&["--project-agent-clients"]).ok()?;
            let data = toml_file(&file)?;
            let own = &data["mcp_servers"]["mios-control"];
            for key in ["required", "startup_timeout_sec"] {
                assert_eq!(own[key], policy[key], "{row} {key}");
            }
            assert_eq!(own["enabled"].as_bool(), Some(true), "{row}");
            assert_eq!(data["model_verbosity"], client["values"]["model_verbosity"]);
            for name in ["TMUX", "TMUX_PANE"] {
                assert!(own["env_vars"].as_array().unwrap().contains(&name.into()), "{row} {name}");
            }
            let program = "/usr/libexec/mios/mios-mcp-server".into();
            assert!(own["args"].as_array().unwrap().contains(&program), "{row}");
            assert_eq!(data["model_provider"].as_str(), Some("operator"));
            assert_eq!(data["model"].as_str(), Some("operator-model"));
            let kept = toml::toml! { command = "/operator/tool"
            required = false
            startup_timeout_sec = 2 };
            assert_eq!(data["mcp_servers"]["operator-service"], kept.into(), "{row}");
            let before = fs::read(&file)?;
            server.run(&["--project-agent-clients"]).ok()?;
            assert_eq!(fs::read(&file)?, before, "{row}: a second run changed the file");
        }
        Ok(())
    }),
    ("a local agent starts only once inference answers; a cloud agent and a question need none", || {
        let server = Server::new()?;
        let (up, down) = (("exit 0", 3), ("exit 2", 3));
        let backend = "Agent runtime_backend must be native, local, or cloud";
        let seconds = "[mcp.tmux].timeout_s must be a positive integer";
        // backend, words, inference and its time limit, then: exit, probes, projections, launches, problem
        let rows: [(Value, &[&str], _, _, _); 14] = [
            ("local".into(), &["work"], up, (0, 1, 1, 1), ""),
            ("local".into(), &["work"], down, (69, 1, 0, 0), "unavailable"),
            ("local".into(), &["work"], ("exit 0", 0), (1, 0, 0, 0), seconds),
            ("local".into(), &["--version"], down, (0, 0, 0, 1), ""),
            ("local".into(), &["-v"], down, (0, 0, 0, 1), ""),
            ("local".into(), &["--help"], down, (0, 0, 0, 1), ""),
            ("local".into(), &["-h"], down, (0, 0, 0, 1), ""),
            ("cloud".into(), &["work"], down, (0, 0, 1, 1), ""),
            ("native".into(), &["app-server", "--help"], down, (0, 0, 0, 1), ""),
            ("native".into(), &["--", "--help"], down, (0, 0, 1, 1), ""),
            ("unknown".into(), &["work"], up, (1, 0, 0, 0), backend),
            (1.into(), &["work"], up, (1, 0, 0, 0), backend),
            (Value::Array(vec![]), &["work"], up, (1, 0, 0, 0), backend),
            ("cloud".into(), &["--help"], down, (0, 0, 0, 1), ""),
        ];
        for (kind, words, probe, expected, problem) in rows {
            let row = format!("{kind} {words:?} {probe:?}");
            // A binding that is no desktop pane fails any launch that looks at it.
            let binding = expected.2 == 0;
            let seen = server.launch(&agent(kind), words, probe, |run| match binding {
                true => run
                    .env("MIOS_TMUX_UI_SOCKET", "/nonexistent/mios-inspect")
                    .env("MIOS_TMUX_UI_PANE", "%8")
                    .env("MIOS_WORKER_LAUNCH_ID", "launch-id"),
                false => run.input("private-value"),
            })?;
            assert_eq!(seen.summary(), expected, "{row}\n{}", seen.done.err);
            if expected.3 == 1 {
                assert_eq!(seen.launches, [words.join("\t")], "{row}");
            }
            let refusal = format!("mios-mcp-server: {problem}\n");
            has(&seen.done.err, &[if expected.0 == 1 { &refusal } else { problem }])?;
        }
        // The local address is the local agent's alone.
        let endpoint = "https://operator.invalid/v1";
        for (kind, given, wanted) in [("cloud", "", None), ("cloud", endpoint, Some(endpoint)), ("local", "", Some(""))] {
            let set = |run: Run| if given.is_empty() { run } else { run.env("OPENAI_BASE_URL", given) };
            server.launch(&agent(kind), &["work"], up, set)?;
            let seen = fs::read_to_string(server.at("agent.env"))?;
            let value = |name: &str| seen.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('='));
            match wanted {
                Some("") => assert!(value("OPENAI_BASE_URL").is_some() && value("OPENAI_API_BASE").is_some()),
                _ => assert_eq!((value("OPENAI_BASE_URL"), value("OPENAI_API_BASE")), (wanted, None)),
            }
        }
        Ok(())
    }),
    ("a failed inference check names its reason, tells nothing private and changes no provider", || {
        let server = Server::new()?;
        let config = server.at("home/config.toml");
        let original = "model_provider = \"mios\"\n";
        write(&config, original);
        let budget = 1;
        for (probe, reason) in [("exit 7", "unavailable"), ("exec sleep 30", "timed out"), ("", "Could not run")] {
            let began = Instant::now();
            let codex = toml::toml! { name = "codex"
            kind = "npm" };
            let seen = server.launch(&codex, &["private-value"], (probe, budget), |run| {
                run.input("private-value").env("MIOS_AGENT_ROLE", "head").env("CODEX_HOME", server.at("home"))
            })?;
            let started = usize::from(!probe.is_empty());
            assert_eq!(seen.summary(), (69, started, 0, 0), "{reason}\n{}", seen.done.err);
            assert_eq!(fs::read_to_string(&config)?, original, "{reason}");
            has(&seen.done.err, &[reason, "provider selection is unchanged"])?;
            lacks(&(seen.done.out + &seen.done.err), &["private-value", "panicked"])?;
            if reason == "timed out" {
                // The configured time and ten seconds more, and not the whole time the probe would take.
                let limit = Duration::from_secs(budget as u64 + 10);
                let spent = began.elapsed();
                assert!(spent >= limit && spent < Duration::from_secs(30), "{spent:?}");
            }
            if started == 1 {
                assert_eq!(fs::read_to_string(server.at("stdin"))?, "", "the probe read the caller's input");
            }
        }
        Ok(())
    }),
    ("a worker opens a CLI only in a clean folder that this CLI trusts", || {
        let server = Server::new()?;
        let folder = server.at("repo");
        run("sh")
            .args(["-c", "umask 022; git init -q \"$0\" && git -C \"$0\" -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m base"])
            .args([&folder])
            .ok()?;
        let start = |name: &str, words: &[&str], role: &str| {
            let set = |run: Run| run.dir(&folder).env("MIOS_AGENT_ROLE", role);
            server.launch(tool(name), words, ("exit 0", 3), set)
        };
        let settings = server.at("home/.codex/config.toml");
        for (step, name, words, problem) in [
            ("untrusted", "agy", &["-p", "task"][..], ""),
            ("untrusted", "claude", &["-p", "task"], ""),
            ("untrusted", "codex", &["exec", "task"], ""),
            ("untrusted", "opencode", &["run", "task"], ""),
            ("untrusted", "agy", &["-i", "task"], "folder_trust_unverified"),
            ("untrusted", "claude", &["task"], "folder_trust_unverified"),
            ("untrusted", "codex", &["task"], "folder_trust_unverified"),
            ("untrusted", "vibe", &["task"], "folder_trust_unsupported_mechanism"),
            ("trusted", "codex", &["task"], ""),
            ("dirty", "codex", &["task"], "folder_trust_dirty_worktree"),
            ("dirty", "opencode", &["--prompt", "task"], "folder_trust_dirty_worktree"),
        ] {
            let row = format!("{step} {name} {words:?}");
            if step != "untrusted" {
                write(&settings, &format!("[projects.\"{}\"]\ntrust_level = \"trusted\"\n", folder.display()));
                run("chmod").args(["-R", "go=", ".codex"]).dir(&server.at("home")).ok()?;
            }
            if step == "dirty" {
                write(&folder.join("dirty.txt"), "x");
            }
            let seen = start(name, words, "worker")?;
            if problem.is_empty() {
                assert_eq!(seen.summary(), (0, 0, 1, 1), "{row}\n{}", seen.done.err);
            } else {
                assert_eq!(seen.summary(), (1, 0, 0, 0), "{row}\n{}", seen.done.err);
                has(&seen.done.err, &[&format!("mios-mcp-server: {problem}\n")])?;
            }
        }
        // The workspace tools are approved in front of the caller's own words.
        fs::remove_file(folder.join("dirty.txt"))?;
        for role in ["head", "worker"] {
            let seen = start("codex", &["--", "--help"], role)?;
            assert_eq!(seen.summary(), (0, 0, 1, 1), "{role}\n{}", seen.done.err);
            let own = seen.launches[0].strip_suffix("\t--\t--help").expect(role);
            assert!(own.starts_with("-c\t") && !own.contains("\t--\t"), "{own}");
            let approves = |word: &str| word.contains("mcp_servers.mios-control.tools.") && word.contains("approval_mode=\"approve\"");
            assert!(own.split('\t').any(approves), "{own}");
        }
        Ok(())
    }),
    ("the server's link runs the relay program, which answers under that name", || {
        let link = "usr/libexec/mios/mios-mcp-server";
        assert_eq!(files(&format!("^{link}$")), [link]);
        assert_eq!(fs::read_link(repo().join(link))?, Path::new("mios-agent-relay"));
        let help = native("mios-agent-relay").args(["run", "mios-mcp-server", "--help"]).ok()?;
        has(&help, &["MiOS MCP server"])
    }),
    ("the guards against injected text are on, at least to record", || {
        let security = setting(&["security"]);
        for guard in ["rule_of_two_mode", "quarantine_mode", "principal_bind_mode"] {
            assert_eq!(security[guard], "audit".into(), "{guard}");
        }
        assert_eq!(security["provenance_taint"], true.into());
        for list in ["firewall_high_privilege_verbs", "text_view_taint_prefixes"] {
            assert!(!security[list].as_array().unwrap().is_empty(), "{list}");
        }
        assert!(security["taint_verbs"].is_array());
        Ok(())
    }),
    ("the server asks agent-pipe on the socket that systemd opens for it", || {
        let socket = "/run/mios-agent-pipe/agent-pipe.sock";
        let opened = setting(&["units", "mios-agent-pipe.socket", "Socket", "ListenStream"]);
        assert!(opened.as_array().unwrap().contains(&socket.into()), "{opened}");
        // Its own port is taken, so it says where it would ask and ends.
        let server = Server::new()?;
        write(&server.at("host.toml"), "");
        let held = TcpListener::bind("127.0.0.1:0")?;
        let port = format!("--port={}", held.local_addr()?.port());
        for (named, asked) in [("", format!("unix://{socket}")), ("http://h:1/", "http://h:1".into())] {
            let run = server.run(&["--http", &port]).env("MIOS_AGENT_PIPE_URL", named);
            run.refused(&format!("(verb relay -> {asked})"))?;
        }
        Ok(())
    }),
    ("a delegated task goes to the configured agent-pipe port", || {
        let dir = tempfile::tempdir()?;
        let vendor = dir.path().join("vendor.toml");
        let ask = |config: &str| {
            write(&vendor, config);
            layers(miosd("mios-a2a-delegate"), Path::new("/nonexistent"))
                .env("MIOS_VENDOR_TOML", &vendor)
                .env("MIOS_PORTS_AGENT_PIPE", "bogus")
                .args(["--list-peers"])
        };
        ask("[ports]\n").refused("[ports].agent_pipe")?;
        let peer = TcpListener::bind("127.0.0.1:0")?;
        let port = peer.local_addr()?.port();
        let served = std::thread::spawn(move || {
            let (mut stream, _) = peer.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"peers\": []}";
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        let answer = ask(&format!("[ports]\nagent_pipe = {port}\n")).ok()?;
        assert_eq!(serde_json::from_str::<serde_json::Value>(&answer)?, serde_json::json!({"peers": []}));
        let request = served.join().unwrap();
        assert!(request.starts_with("GET /v1/a2a/peers HTTP/1.1\r\n"), "{request}");
        Ok(())
    }),
    ("the devcontainer and the peer test take their ports from the settings", || {
        let retired = setting(&["docs", "retired_ports"]).as_array().unwrap();
        let ports = [setting(&["ports", "agent_pipe"]), setting(&["ports", "mcp"])];
        let ports: Vec<String> = ports.into_iter().chain(retired).map(Value::to_string).collect();
        let literal = regex::Regex::new(&format!(r"(^|[^\d.])({})(\D|$)", ports.join("|")))?;
        assert!(literal.is_match(&format!("url = 'http://localhost:{}'", ports[0])));
        assert!(!literal.is_match(&format!("{}00", ports[0])));
        let boot = ".devcontainer/boot-mios-systems.sh";
        for file in ["usr/libexec/mios/mios-a2a-test", boot] {
            let found: Vec<&str> = text(file).lines().filter(|line| literal.is_match(line)).collect();
            assert!(found.is_empty(), "{file}: {found:?}");
        }
        has(text(boot), &["ports mcp ", "mios-mcp-server --http", "mios-agent-pipe-dev\" start"])
    }),
    ("the service gets its port from install.env, never from the unit", || {
        let dir = tempfile::tempdir()?;
        let env = dir.path().join("install.env");
        let file = env.display().to_string();
        native("miosd").args(["render-ports", "--toml", VENDOR, "--out", &file]).ok()?;
        let port = setting(&["ports", "mcp"]).as_integer().unwrap()
            + 10_000 * setting(&["ports", "stack_id"]).as_integer().unwrap();
        let rendered = fs::read_to_string(&env)?;
        assert!(rendered.lines().any(|line| line == format!("MIOS_PORTS_MCP={port}")), "{rendered}");

        let unit = text("usr/lib/systemd/system/mios-mcp.service");
        let table = setting(&["units", "mios-mcp.service", "Service"]);
        let source = "-/etc/mios/install.env";
        assert_eq!(unit_values(unit, "Service", "EnvironmentFile"), [source]);
        assert_eq!(table["EnvironmentFile"].as_str(), Some(source));
        let declared = match table.get("Environment") {
            Some(Value::Array(rows)) => rows.iter().filter_map(Value::as_str).collect(),
            other => Vec::from_iter(other.and_then(Value::as_str)),
        };
        assert!(port_literals(declared).is_empty());
        assert!(port_literals(unit_values(unit, "Service", "Environment")).is_empty());
        let planted = unit.replace("[Service]\n", "[Service]\nEnvironment=MIOS_PORTS_MCP=1\n");
        let found = port_literals(unit_values(&planted, "Service", "Environment"));
        assert_eq!(found, ["MIOS_PORTS_MCP=1"]);
        Ok(())
    }),
    ("the runner recovers a missing port or address from the resolver, but only a valid local one", || {
        let runner = Runner::new();
        let resolved = |name: &str| -> Result<String, Box<dyn Error>> {
            let run = layers(native("miosd"), Path::new("/nonexistent")).args(["env", name]);
            Ok(run.ok()?.trim().to_owned())
        };
        let (endpoint, port) = (resolved("MIOS_AI_ENDPOINT")?, resolved("MIOS_PORTS_MCP")?);
        let pipe = resolved("MIOS_PORTS_AGENT_PIPE")?;
        let (endpoint, port) = (endpoint.as_str(), port.as_str());
        let started = format!("ARGV[tool][--http]\nhttp=1 ep={endpoint} port={port} cwd={}\n", runner.dir.path().canonicalize()?.display());
        let (no_port, no_address) = ("MIOS_PORTS_MCP is unset", "MIOS_AI_ENDPOINT is unset");
        // what the unit gives (address, port), what the resolver prints and its exit status, the refusal
        for (given, printed, problem) in [
            ((endpoint, port), None, ""),
            ((endpoint, ""), None, no_port),
            (("", port), Some((endpoint, port, 0)), ""),
            (("", ""), Some((endpoint, port, 0)), ""),
            (("", ""), Some(("https://example.invalid/v1", port, 0)), no_address),
            (("", ""), Some(("http://localhost:1/v1", port, 0)), no_address),
            (("", ""), Some((endpoint, "0", 0)), no_port),
            (("", ""), Some((endpoint, "65536", 0)), no_port),
            (("", ""), Some((endpoint, "not-a-port", 0)), no_port),
            (("", ""), Some((endpoint, port, 1)), no_address),
        ] {
            let row = format!("{given:?} {printed:?}");
            let resolver = runner.dir.path().join("bin/resolver");
            let _ = fs::remove_file(&resolver);
            if let Some((address, port, status)) = printed {
                let script = format!(
                    "#!/bin/sh\n[ \"$*\" = --emit=install-env ] || exit 91\ncat <<'E'\n\
                     MIOS_AI_ENDPOINT={address}\nMIOS_PORTS_AGENT_PIPE={pipe}\nMIOS_PORTS_MCP={port}\nE\nexit {status}\n"
                );
                stand_in(runner.dir.path(), "bin/resolver", &script);
            }
            let env = [("MIOS_AI_ENDPOINT", given.0), ("MIOS_PORTS_MCP", given.1)];
            let env: Vec<_> = env.into_iter().filter(|(_, value)| !value.is_empty()).collect();
            let done = runner.run(&[], &env).done()?;
            if problem.is_empty() {
                assert_eq!((done.code, &done.out), (0, &started), "{row}\n{}", done.err);
            } else {
                assert!(done.code != 0 && done.out.is_empty(), "{row}\n{}", done.out);
                has(&done.err, &[problem]).map_err(|why| format!("{row}: {why}\n{}", done.err))?;
            }
        }
        Ok(())
    }),
    ("the runner hands over to the native launcher only when that is switched on", || {
        assert_eq!(setting(&["migration", "use_rust_mcp_runner"]).as_bool(), Some(false));
        let runner = Runner::new();
        let bin = runner.dir.path().join("bin").display().to_string();
        let go = |words: &[&str], flag: &str, bin: &str| {
            let switch = [("MIOS_MIGRATION_USE_RUST_MCP_RUNNER", flag), ("MIOS_NATIVE_BIN_DIR", bin)];
            runner.run(words, &[&GIVEN[..], &switch].concat())
        };
        let words = ["srv", "a b", "$(touch x)", ";rm", "--k=v w"];
        let seen = go(&words, "true", &bin).ok()?;
        has(&seen, &["ARGV[mios-mcp-runner][srv][a b][$(touch x)][;rm][--k=v w]\n", " ep=http://x/v1 "])?;
        let done = go(&["../etc"], "false", &bin).done()?;
        assert_eq!((done.code, done.out.as_str()), (1, ""));
        let done = go(&["x"], "true", "/nonexistent").done()?;
        assert_eq!(done.code, 127);
        has(&done.err, &["native launcher unavailable"])
    }),
    ("the native launcher starts, refuses and sandboxes exactly as the script does", || {
        let runner = Runner::new();
        let program = built("mios-mcp-runner")?;
        let both = |words: &[&str], env: &[(&str, &str)]| -> Result<_, Box<dyn Error>> {
            let script = runner.run(words, env).done()?;
            let native = runner.environment(run(&program).args(words), env).done()?;
            assert_eq!((native.code, &native.out), (script.code, &script.out), "{words:?}\n{}", native.err);
            let last = |done: &Done| done.err.lines().last().map(str::to_owned);
            Ok((script.code, script.out.clone(), last(&script), last(&native)))
        };
        let (code, out, ..) = both(&["tool", "a b", "$(touch pwned)", ";x", "--k=v w", "*"], &GIVEN)?;
        assert_eq!(code, 0);
        has(&out, &["ARGV[tool][a b][$(touch pwned)][;x][--k=v w][*]\n"])?;
        assert!(!runner.dir.path().join("pwned").exists());

        let sandbox = [&GIVEN[..], &[("MIOS_MCP_SANDBOX", "true")]].concat();
        let (code, out, ..) = both(&["tool", "a b"], &sandbox)?;
        assert_eq!(code, 0);
        has(&out, &["ARGV[podman][run]", "[--network=none]", "[localhost/mios-coderun-sandbox:latest][tool][a b]\n"])?;

        for bad in ["../x", "a/etc/shadow", "/etc/passwd", "/proc/1/environ"] {
            let (code, out, script, native) = both(&["tool", bad], &GIVEN)?;
            let refusal = "{\"error\": \"security: directory traversal blocked by MCP gatekeeper\"}";
            assert_eq!((code, out.as_str()), (1, ""), "{bad}");
            assert_eq!((script.as_deref(), native.as_deref()), (Some(refusal), Some(refusal)), "{bad}");
        }
        let (code, _, script, native) = both(&[], &GIVEN[1..])?;
        assert_eq!(code, 1);
        for said in [script, native] {
            has(&said.unwrap(), &["MIOS_AI_ENDPOINT is unset"])?;
        }
        let absent = runner.environment(run(&program).args(["no-such-server-xyz"]), &GIVEN);
        assert_eq!(absent.done()?.code, 127);
        Ok(())
    }),
];

#[test]
fn server() {
    table(CASES);
}
