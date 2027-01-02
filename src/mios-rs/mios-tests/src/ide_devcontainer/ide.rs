// AI-hint: Tests of the IDE container, its agents, its start page and the remote development engine, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/ide_devcontainer.rs, src/mios-rs/miosd/src/rde.rs, tools/native/mios-gen/src/ide_agents.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// The strings of a settings list.
fn words(list: &toml::Value) -> Vec<&str> {
    let list = list.as_array().unwrap().iter();
    list.filter_map(toml::Value::as_str).collect()
}

/// The rows of the agent catalog.
fn catalog() -> &'static [toml::Value] {
    setting(&["agent_cli", "tools"]).as_array().unwrap()
}
fn names(rows: &[toml::Value]) -> Vec<&str> {
    rows.iter().map(|r| r["name"].as_str().unwrap()).collect()
}

/// What the resolver makes of the shipped settings.
fn resolved(name: &str) -> &'static str {
    let all = text("usr/share/mios/reference/env-baseline.txt").lines();
    let mut found = all.filter_map(|line| line.strip_prefix(name)?.strip_prefix('='));
    found.next().unwrap_or_else(|| panic!("no {name}"))
}

/// A JSON file that may have `//` comment lines.
fn jsonc(path: &str) -> Value {
    let lines = text(path).lines();
    let lines: Vec<&str> = lines
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect();
    serde_json::from_str(&lines.join("\n")).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The program sees the shipped settings and these two tiers, and nothing of this machine.
fn tiers(run: Run, dir: &Path, host: &str, user: &str) -> Run {
    let mut run = run;
    for (tier, body) in [("HOST", host), ("USER", user)] {
        let file = dir.join(tier);
        write(&file, body);
        run = run.env(&format!("MIOS_{tier}_TOML"), file);
        run = run.env(&format!("MIOS_{tier}_TOML_D"), dir.join("none"));
    }
    run
}

/// `miosd rde` with these words after a host and a user tier.
fn rde(dir: &Path, host: &str, user: &str, line: &str) -> Run {
    let work = dir.display().to_string();
    let words = line.split(' ').map(|w| w.replace("WORK", &work));
    let run = native("miosd").args(["rde", "--root"]).args([repo()]);
    tiers(run.args(words), dir, host, user)
}
fn as_json(run: Run) -> Res<Value> {
    Ok(serde_json::from_str(&run.ok()?)?)
}
fn agent_pin(port: &str) -> String {
    format!("[ports.categories.devtools]\npinned = {{ devpod_agent = {port} }}\n")
}

/// `mios-gen ide-agents` on the shipped settings with this user tier; `bin` comes first in PATH.
fn agents(dir: &Path, user: &str, args: &[&str]) -> Run {
    fs::create_dir_all(dir.join("bin")).unwrap();
    let run = native("mios-gen").args(["ide-agents", args[0], "--runtime", "--root"]);
    let run = run.args([repo()]).args(&args[1..]);
    tiers(run, dir, "", user).path_first(&dir.join("bin"))
}

/// The IDE's Quadlet as the generator writes it.
fn quadlet() -> Res<String> {
    let dir = tree(&files(
        r"^usr/(share/mios/mios\.toml|lib/sysusers\.d/.*\.conf)$",
    ));
    let root = dir.path().to_str().unwrap();
    native("mios-gen")
        .args(["pod-quadlets", "--root", root])
        .ok()?;
    let units = dir.path().join("usr/share/containers/systemd");
    let twin = units.join("mios-ide.container");
    assert!(!twin.exists(), "a system unit would run the IDE as root");
    Ok(fs::read_to_string(units.join("users/mios-ide.container"))?)
}

/// Runs the start page's extension in a stand-in editor and prints what it did there.
const START_PAGE: &str = r#"
const [extension, files] = process.argv.slice(1), path = require('node:path'), Module = require('node:module')
const seen = {commands: [], sent: [], panels: []}, uri = f => ({scheme: 'file', fsPath: f})
let click
const vscode = {
  window: {
    terminals: [], showWarningMessage() {},
    createStatusBarItem: () => ({show() {}}),
    createTerminal: () => ({show() {}, sendText: t => seen.sent.push(t)}),
    createWebviewPanel: (id, title) => {
      const panel = {webview: {onDidReceiveMessage: f => { click = f }}, onDidDispose() {}, reveal() {}}
      seen.panels.push(panel.webview)
      return panel
    }},
  workspace: {
    isTrusted: false, workspaceFile: files ? uri(files + '/mios.code-workspace') : undefined,
    workspaceFolders: files ? [{uri: uri(files + '/MiOS')}] : [],
    getConfiguration: () => ({get: k => packageJSON.contributes.configuration.properties['mios.' + k].default})},
  commands: {executeCommand: async () => {}, registerCommand: id => seen.commands.push(id)},
  Uri: {joinPath: (u, f) => uri(path.join(u.fsPath, f))}, TerminalLocation: {}, ViewColumn: {}, StatusBarAlignment: {}}
const load = Module._load
Module._load = (name, ...rest) => name === 'vscode' ? vscode : load(name, ...rest)
const packageJSON = require(extension + '/package.json')
if (!vscode.workspace.isTrusted && packageJSON.capabilities?.untrustedWorkspaces?.supported !== true)
  throw new Error('an untrusted workspace switches the extension off')
const context = {subscriptions: [], extension: {packageJSON}, asAbsolutePath: f => path.join(extension, f)}
Promise.resolve(require(extension + '/extension.js').activate(context)).then(async () => {
  await click?.('head:grok')
  setTimeout(() => console.log(JSON.stringify({commands: seen.commands, sent: seen.sent, pages: seen.panels.map(p => p.html)})), 0)
})
"#;

const CASES: &[Case] = &[
    (
        "the IDE is one user unit, on every blade that serves",
        || {
            let unit = setting(&["ide", "unit"]).as_str().unwrap();
            assert_eq!(setting(&["units", "code_server"]).as_str(), Some(unit));
            assert_eq!(setting(&["ide", "enabled"]).as_bool(), Some(true));
            assert!(words(setting(&["quadlets", "scope", "user"])).contains(&"mios-ide"));
            // Its image is built on the host, so the image build must not bind it.
            assert!(words(setting(&["build", "bake", "firstboot_tokens"])).contains(&"mios-ide"));
            let old = setting(&["quadlets", "enable"]).get("mios-code-server");
            assert_ne!(old.and_then(toml::Value::as_bool), Some(true));
            let needs = words(setting(&["blade", "requires", "mios-ide"]));
            for (kind, grants) in setting(&["blade", "archetypes"]).as_table().unwrap() {
                let grants = words(grants);
                let runs = needs.iter().all(|need| grants.contains(need));
                assert_eq!(runs, !grants.is_empty(), "{kind}");
            }
            Ok(())
        },
    ),
    (
        "the tailnet reaches the IDE through the MiOS sign-in",
        || {
            let route = setting(&["tailscale", "serve", "routes", "code_server"]);
            for key in ["enabled", "require_auth"] {
                assert_eq!(route[key].as_bool(), Some(true), "{key}");
            }
            assert_eq!(route["upstream"].as_str(), Some("code_server"));
            assert!(route.get("credential").is_none());
            let surfaces = setting(&["security", "credential_apply", "surfaces"]);
            assert!(!words(surfaces).contains(&"code_server"));
            let served = setting(&["tailscale", "services", "code-server", "routes"]);
            assert_eq!(words(served), ["code_server"]);
            let transport = setting(&["remote", "transports", "code-server"]);
            for (key, want) in [
                ("port", "code_server"),
                ("unit", "${MIOS_IDE_UNIT}"),
                ("scope", "user"),
                ("provided_by", "ide"),
            ] {
                assert_eq!(transport[key].as_str(), Some(want), "{key}");
            }
            assert_eq!(words(setting(&["remote", "apps", "order"])), ["ide"]);
            let app = setting(&["remote", "apps", "ide", "transport"]);
            assert_eq!(app.as_str(), Some("code-server"));
            assert!(!words(setting(&["remote", "sessions", "order"])).contains(&"ide"));
            Ok(())
        },
    ),
    (
        "the IDE container is the operator's, behind the Portal",
        || {
            let unit = quadlet()?;
            let get = |section, key| unit_values(&unit, section, key);
            let ide = |key| setting(&["ide", key]).as_str().unwrap();
            lacks(&unit, &["${", "privileged", "/run/podman"])?;
            for (key, want) in [
                ("UserNS", "keep-id"),
                ("User", "%U"),
                ("Group", "%G"),
                ("Pull", "never"),
                ("Image", ide("image")),
            ] {
                assert_eq!(get("Container", key), [want], "{key}");
            }

            // Without a sign-in of its own it listens on no port, only on a socket the Portal may open.
            let (web, home) = (ide("web_dir"), resolved("MIOS_PATHS_VAR_IDE_DIR"));
            let exec = get("Container", "Exec")[0];
            has(
                exec,
                &[
                    "--auth none ",
                    &format!("--socket {web}/code-server.sock --socket-mode 660 "),
                    &format!("--config {home}/.config/code-server/config.yaml "),
                ],
            )?;
            lacks(exec, &["--bind-addr"])?;
            let folders = text("usr/lib/tmpfiles.d/50-mios.conf").lines();
            let folders: Vec<&str> = folders
                .filter(|l| [web, home].contains(&l.split(' ').nth(1).unwrap_or("")))
                .collect();
            let want = [
                format!("d {home} 0750 1000 1000 -"),
                format!("d {web} 2750 1000 mios-agent-pipe -"),
            ];
            assert_eq!(folders, want);
            for file in files(r"^usr/lib/sysusers\.d/") {
                for line in text(file).lines().filter(|l| l.starts_with("m ")) {
                    let group = line.split_whitespace().nth(2);
                    assert_ne!(group, Some("mios-agent-pipe"), "may open the IDE: {line}");
                }
            }
            let portal = text("usr/lib/systemd/system/mios-agent-pipe.service");
            let lists = |section, key| unit_values(portal, section, key).join(" ");
            has(&lists("Service", "Sockets"), &["mios-ide-web.socket"])?;
            // A taken port must not stop the Portal.
            lacks(&lists("Unit", "Requires"), &["mios-ide-web.socket"])?;
            let socket = text("usr/lib/systemd/system/mios-ide-web.socket");
            let port = setting(&["ports", "code_server"]).to_string();
            let listen = unit_values(socket, "Socket", "ListenStream");
            assert!(listen.len() == 1 && listen[0].contains(&port), "{listen:?}");

            // The host's own files are there to read; the checkouts and the home are the operator's.
            let mounts = get("Container", "Volume");
            let (work, podman) = (resolved("MIOS_WORKSPACE_ROOT"), ide("podman_dir"));
            let account = resolved("MIOS_IDE_HOME");
            for mount in [
                format!("{home}:{home}"),
                format!("{home}/workspaces:{work}"),
                format!("/:{}:ro,rslave", resolved("MIOS_IDE_SYSTEM_ROOT")),
                format!("%t/podman:{podman}"),
                format!("{web}:{web}"),
                // A named volume: podman fills it from the image and keeps it; a path would hide the image's home.
                format!("{}:{account}", ide("home_volume")),
            ] {
                assert!(mounts.contains(&mount.as_str()), "no {mount}: {mounts:?}");
            }
            assert!(!ide("home_volume").contains('/'));
            let covered = [format!("{work}/{}", resolved("MIOS_WORKSPACE_PRIMARY"))];
            for mount in &mounts {
                let parts: Vec<&str> = mount.split(':').collect();
                assert!(!covered.contains(&parts[1].to_string()), "hides: {mount}");
                let host = ["/", "/usr", "/etc"].contains(&parts[0]);
                assert!(!host || parts[2].starts_with("ro"), "writable: {mount}");
            }
            let homes = mounts.iter().filter(|m| m.contains(&format!(":{account}")));
            assert_eq!(homes.count(), 1);
            let open = resolved("MIOS_WORKSPACE_CODE_WORKSPACE");
            assert!(exec.ends_with(&format!(" {work}/{open}")), "{exec}");

            // Podman inside is the operator's own.
            let env = get("Container", "Environment");
            for name in ["CONTAINER_HOST", "DOCKER_HOST"] {
                let value = format!("{name}=unix://{podman}/podman.sock");
                assert!(env.contains(&value.as_str()), "{name}");
            }
            for key in ["Wants", "After"] {
                has(&get("Unit", key).join(" "), &["podman.socket"])?;
            }

            for (key, name) in [
                ("MemoryHigh", "memory_high"),
                ("MemoryMax", "memory_max"),
                ("CPUWeight", "cpu_weight"),
                ("IOWeight", "io_weight"),
                ("TimeoutStartSec", "build_timeout"),
            ] {
                let want = setting(&["ide", name]).to_string();
                assert_eq!(get("Service", key), [want.trim_matches('"')], "{key}");
            }
            let quota = get("Service", "CPUQuota");
            let percent = quota[0].strip_suffix('%').unwrap().parse::<u32>()?;
            assert!(quota.len() == 1 && percent > 0);
            assert_eq!(get("Service", "Delegate"), ["yes"]);
            let allowed = get("Service", "ExecCondition");
            assert_eq!(allowed, ["/usr/bin/miosd ide allowed"]);
            let before = get("Service", "ExecStartPre");
            let want = [
                "/usr/bin/miosd ide prepare",
                "/usr/bin/miosd build-if-missing ide",
            ];
            assert_eq!(before, want);
            Ok(())
        },
    ),
    ("the sign-in service may write the IDE's home", || {
        let unit = text("usr/lib/systemd/system/mios-credential-apply.service");
        let paths = unit_values(unit, "Service", "ReadWritePaths").join(" ");
        let paths: Vec<&str> = paths.split_whitespace().collect();
        assert!(paths.contains(&"-/var/lib/mios/ide"));
        assert!(!paths.contains(&"-/var/lib/mios/agents"));
        Ok(())
    }),
    (
        "the workspace holds the core checkouts by their names",
        || {
            let repos = setting(&["workspace", "repos"]).as_array().unwrap();
            let core = ["MiOS", "mios-bootstrap", "-dev-loop", "mios-micro"];
            assert_eq!(names(repos), core);
            let dev_loop = &repos[2]["url"];
            assert_eq!(dev_loop.as_str(), Some("${MIOS_URLS_DEV_LOOP_REPO}"));
            has(resolved("MIOS_URLS_DEV_LOOP_REPO"), &["/-dev-loop.git"])?;
            let folders = repos.iter().map(|repo| {
                let name = repo["name"].as_str().unwrap();
                let own = Some(name) == setting(&["workspace", "primary"]).as_str();
                let path = if own {
                    ".".into()
                } else {
                    format!("../{name}")
                };
                json!({"name": repo["label"].as_str(), "path": path})
            });
            let file = setting(&["workspace", "code_workspace"]).as_str().unwrap();
            assert_eq!(jsonc(file)["folders"], json!(folders.collect::<Vec<_>>()));
            let overlay = setting(&["workspace", "overlay"]);
            assert_eq!(overlay["repo"].as_str(), Some("MiOS"));
            assert_eq!(words(&overlay["trees"]), ["usr", "etc"]);
            Ok(())
        },
    ),
    ("the start page opens with a button for every agent", || {
        if !installed("node") {
            return skip("no node");
        }
        let page = |root: &str| {
            let extension = repo().join("usr/share/mios/extensions/mios-workspace");
            let run = run("node").args(["-e", START_PAGE]).args([extension]);
            as_json(run.args([root]).env("MIOS_TOML_ROOT", repo()))
        };
        assert_eq!(page("")?, json!({"commands": [], "sent": [], "pages": []}));
        let did = page("/somewhere")?;
        let commands = json!(["mios.home", "mios.terminal", "mios.newTerminal"]);
        assert_eq!(did["commands"], commands);
        assert_eq!(did["sent"], json!(["mios agent grok"]));
        assert_eq!(did["pages"].as_array().unwrap().len(), 1);
        let html = did["pages"][0].as_str().unwrap();
        let heads: Vec<&str> = html.split("data-id=\"head:").skip(1).collect();
        let heads: Vec<&str> = heads.iter().map(|h| h.split('"').next().unwrap()).collect();
        assert_eq!(heads, names(catalog()));
        has(html, &["Start here", "<kbd>Ctrl+Alt+T</kbd>"])?;
        lacks(html, &["NONCE", "HEADS", "KEY:"])
    }),
    ("the workspace keys work outside the terminal too", || {
        let skel = jsonc("etc/skel/.local/share/code-server/User/keybindings.json");
        let shipped = jsonc("usr/share/mios/extensions/mios-workspace/package.json");
        let shipped = &shipped["contributes"]["keybindings"];
        let keys = setting(&["keybindings", "vscode_workspace"]);
        let commands = ["mios.home", "mios.terminal", "mios.newTerminal"];
        for (row, command) in keys.as_array().unwrap().iter().zip(commands) {
            let want = json!({"command": command, "key": row["key"].as_str()});
            // The global row leads; a later one only steps in while the workspace is not ready.
            let same_key = |other: &&Value| other["key"].as_str() == row["key"].as_str();
            let mut rows = skel.as_array().unwrap().iter().filter(same_key);
            assert_eq!(rows.next(), Some(&want));
            assert!(
                rows.all(|later| later["when"] == "!mios.workspaceReady"),
                "{want}"
            );
            let mut own = want.clone();
            own["when"] = json!("mios.workspaceReady");
            assert!(shipped.as_array().unwrap().contains(&own), "{own}");
        }
        assert_eq!(keys.as_array().unwrap().len(), 3);
        Ok(())
    }),
    ("the terminal font has the powerline glyph", || {
        let font = "/usr/share/fonts/geist-nerd/GeistMonoNerdFontMono-Regular.otf";
        if !installed("hb-shape") || !Path::new(font).is_file() {
            return skip("no hb-shape or no baked font");
        }
        let shaped = run("hb-shape").args([font, "\u{e0b0}"]).ok()?;
        assert!(!shaped.trim().is_empty());
        lacks(&shaped, &[".notdef"])
    }),
    (
        "code-server serves the baked fonts after the sign-in",
        served_fonts,
    ),
    ("every agent has a place in the shipped IDE", || {
        let dir = tempfile::tempdir()?;
        let rows = catalog();
        agents(dir.path(), "", &["check"]).ok()?;
        let plan = as_json(agents(dir.path(), "", &["plan", "--update"]))?;
        let prefix = resolved("MIOS_IDE_AGENTS_PREFIX");
        assert_eq!(plan["prefix"], prefix);
        let inside = |path: &str| path.starts_with(&format!("{prefix}/"));
        let planned = plan["rows"].as_array().unwrap();
        let named: Vec<&str> = planned
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .collect();
        assert_eq!(named, names(rows));
        for row in planned {
            assert!(row["method"] == "image" || inside(row["bin"].as_str().unwrap()));
        }
        let mut packages = Vec::new();
        for step in plan["steps"].as_array().unwrap() {
            for argv in step["argv"].as_array().unwrap() {
                let argv: Vec<&str> = argv
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(Value::as_str)
                    .collect();
                for (i, arg) in argv.iter().enumerate() {
                    let target = ["--prefix", "--dir"].contains(arg);
                    assert!(!target || inside(argv[i + 1]), "{argv:?}");
                    assert!(!arg.starts_with("/usr/"), "{argv:?}");
                }
                if step["method"] == "npm" {
                    packages.push(argv.last().unwrap().to_string());
                }
            }
            for (name, value) in step["env"].as_object().unwrap() {
                let folder = name.ends_with("_DIR") || name.ends_with("_cache");
                assert!(!folder || inside(value.as_str().unwrap()), "{name}");
            }
        }
        // Two rows may share a package; it is installed once.
        let mut want: Vec<String> = Vec::new();
        for row in rows {
            let npm = ["npm", "cloud"].contains(&row["kind"].as_str().unwrap());
            if let Some(name) = row.get("package").and_then(|p| p.as_str()).filter(|_| npm) {
                let channel = setting(&["ide", "agents", "channel"]).as_str().unwrap();
                let package = format!("{name}@{channel}");
                if !want.contains(&package) {
                    want.push(package);
                }
            }
        }
        assert_eq!(packages, want);

        // A name the catalog lacks is refused; one a person leaves out is gone, with its extension.
        let user = "[ide.agents]\ntools = [\"no-such-row\"]\n";
        agents(dir.path(), user, &["plan"]).refused("no-such-row")?;
        let declared = setting(&["ide", "extensions", "install"])
            .as_array()
            .unwrap();
        let out = declared[0]["agent"].as_str().unwrap();
        let less = format!("[ide.agents]\nexclude = [\"{out}\"]\n");
        let plan = agents(dir.path(), &less, &["plan"]).ok()?;
        lacks(&plan, &[&format!("\"name\": \"{out}\"")])?;
        let ids = |rows: &[toml::Value]| -> String {
            rows.iter()
                .map(|r| format!("{}\n", r["id"].as_str().unwrap()))
                .collect()
        };
        for (user, want) in [
            ("", ids(declared)),
            (&less, ids(&declared[1..])),
            ("[ide.extensions]\nenabled = false\n", String::new()),
        ] {
            assert_eq!(agents(dir.path(), user, &["extensions"]).ok()?, want);
        }
        Ok(())
    }),
    (
        "agent installs land in the prefix once, and again on update",
        || {
            let dir = tempfile::tempdir()?;
            let (at, prefix) = (dir.path(), dir.path().join("prefix"));
            fs::create_dir(&prefix)?;
            let rows: Vec<toml::Value> = catalog()
                .iter()
                .filter(|r| r["kind"].as_str() == Some("npm"))
                .cloned()
                .collect();
            let mut commands = HashMap::new();
            for row in &rows {
                let command = row["launch_template"].as_str().unwrap();
                let command = command.split(' ').next().unwrap();
                commands.insert(row["package"].as_str().unwrap(), command);
            }
            let arms: String = commands
                .iter()
                .map(|(package, command)| format!("{package}) name={command};;\n"))
                .collect();
            let user = format!(
                "[ide.agents]\nprefix = {:?}\ntools = {:?}\n",
                prefix,
                names(&rows)
            );
            let dry = agents(at, &user, &["install", "--dry-run", "--update"]).ok()?;
            assert_eq!(dry, agents(at, &user, &["plan", "--update"]).ok()?);
            assert_eq!(fs::read_dir(&prefix)?.count(), 0);

            let npm = format!(
            "#!/bin/sh\necho \"$*\" >>\"$0.log\"\n\
             while [ $# -gt 1 ]; do [ \"$1\" = --prefix ] && root=$2; shift; done\n\
             case \"${{1%@*}}\" in\n{arms}esac\n\
             mkdir -p \"$root/bin\"; echo '#!/bin/sh' >\"$root/bin/$name\"; chmod 755 \"$root/bin/$name\"\n"
        );
            stand_in(&at.join("bin"), "npm", &npm);
            let root = run("id").args(["-u"]).ok()?.trim() == "0";
            let gen = repo().join("tools/lib/native.sh");
            let install = |more: &[&str]| -> Res<Done> {
                // The installer refuses root, so root becomes someone else in a namespace of its own.
                let run = if root {
                    run("unshare").args(["-U", "--map-user=1000", "--map-group=1000", "bash"])
                } else {
                    run("bash")
                };
                let run = run.args([gen.to_str().unwrap(), "mios-gen", "ide-agents", "install"]);
                let run = run.args(["--runtime", "--root"]).args([repo()]).args(more);
                tiers(run, at, "", &user).path_first(&at.join("bin")).done()
            };
            if root {
                let user = agents(at, &user, &["install"]);
                user.refused("as root leaves files its owner cannot update")?;
                let probe = run("unshare")
                    .args(["-U", "--map-user=1000", "true"])
                    .done();
                if !probe.is_ok_and(|p| p.code == 0) {
                    return skip("root without user namespaces");
                }
            }
            for (more, calls) in [(&[][..], 1), (&[], 1), (&["--update"], 2)] {
                let done = install(more)?;
                assert_eq!(done.code, 0, "{}", done.err);
                let log = fs::read_to_string(at.join("bin/npm.log"))?;
                assert_eq!(
                    log.lines().count(),
                    calls * commands.len(),
                    "{more:?}\n{log}"
                );
            }
            for command in commands.values() {
                let file = prefix.join("npm/bin").join(command);
                assert_eq!(fs::metadata(file)?.permissions().mode() & 0o777, 0o755);
            }
            let state: Value = serde_json::from_slice(&fs::read(prefix.join(".mios/state.json"))?)?;
            let state = state["rows"].as_object().unwrap();
            assert!(state.len() == rows.len() && state.values().all(|r| r["present"] == true));
            Ok(())
        },
    ),
    ("agent updates wait for the operator", || {
        let dir = tempfile::tempdir()?;
        let update = |more: &[&str]| agents(dir.path(), "", &[&["update"], more].concat()).done();
        let asked = update(&[])?;
        assert_eq!(asked.code, 2, "{asked:?}");
        has(&asked.err, &["needs the operator's OK"])?;
        let plan: Value = serde_json::from_str(&update(&["--dry-run"])?.out)?;
        assert_eq!(plan["mode"], "update");
        Ok(())
    }),
    ("extensions install through the IDE's own command", || {
        let dir = tempfile::tempdir()?;
        let table = setting(&["ide", "extensions"]);
        let ids = table["install"].as_array().unwrap().iter();
        let ids: Vec<&str> = ids.map(|e| e["id"].as_str().unwrap()).collect();
        let have = ids[0].to_uppercase();
        let script = format!(
            "#!/bin/sh\n[ \"$*\" = --list-extensions ] && echo {have} || echo \"$*\" >>\"$0.log\"\n"
        );
        let cli = table["cli"].as_str().unwrap();
        let cli = stand_in(&dir.path().join("bin"), cli, &script);
        for more in [
            &["extensions", "--install"][..],
            &["extensions", "--install", "--update"],
        ] {
            agents(dir.path(), "", more).ok()?;
        }
        let words = |ids: &[&str]| {
            let words: Vec<String> = ids
                .iter()
                .map(|i| format!("--install-extension {i}"))
                .collect();
            words.join(" ")
        };
        let log = fs::read_to_string(cli.with_extension("log"))?;
        let want = format!("{}\n{} --force\n", words(&ids[1..]), words(&ids));
        assert_eq!(log, want);
        Ok(())
    }),
    ("the IDE's terminal gets the agents and no secret", || {
        let dir = tempfile::tempdir()?;
        let ask = |user, endpoint: &str| -> Res<HashMap<String, String>> {
            let mut run = agents(dir.path(), user, &["env"]);
            if !endpoint.is_empty() {
                run = run.env("MIOS_AI_ENDPOINT", endpoint);
            }
            // The shell itself reads the exports.
            let script = format!("env -i sh -c '{}\nenv'", run.ok()?.replace('\'', "'\\''"));
            let seen = self::run("sh").args(["-c", &script]).ok()?;
            let rows = seen.lines().filter_map(|l| l.split_once('='));
            let rows = rows.filter(|(name, _)| *name != "PWD");
            Ok(rows.map(|(k, v)| (k.into(), v.into())).collect())
        };
        let env = ask("", "")?;
        let prefix = resolved("MIOS_IDE_AGENTS_PREFIX");
        let path = format!(
            "{prefix}/npm/bin:{prefix}/bin:{prefix}/native:{}/bin:",
            dir.path().display()
        );
        assert!(env["PATH"].starts_with(&path), "{}", env["PATH"]);
        for name in words(setting(&["ide", "agents", "export"])) {
            assert_eq!(env[name], resolved(name), "{name}");
        }
        let own = catalog()
            .iter()
            .filter_map(|row| row.get("env")?.as_table());
        let own: Vec<_> = own.flatten().collect();
        assert!(!own.is_empty());
        for (name, value) in own {
            assert_eq!(Some(env[name].as_str()), value.as_str(), "{name}");
        }
        let secret = regex::Regex::new("KEY|TOKEN|SECRET|PASSW|CREDENTIAL")?;
        for name in env.keys() {
            assert!(!secret.is_match(name), "{name}");
        }
        let theirs = "http://127.0.0.1:9/v1";
        assert_eq!(ask("", theirs)?["MIOS_AI_ENDPOINT"], theirs);
        let off = "[ide.agents]\nenabled = false\n";
        assert_eq!(agents(dir.path(), off, &["env"]).ok()?, "");
        Ok(())
    }),
    (
        "the IDE starts with private sign-ins and the local agent",
        || {
            let dir = tempfile::tempdir()?;
            let (at, home) = (dir.path(), dir.path().join("home"));
            fs::create_dir(&home)?;
            let config = stand_in(
            at,
            "ai-config",
            "#!/bin/sh\necho \"$*\" >>\"$0.log\"\ncat >/dev/null\n\
             printf '{\"url\": \"%s\", \"model\": \"%s\"}' \"$MIOS_AI_ENDPOINT\" \"$MIOS_AI_GATEWAY_MODEL\"\n",
        );
            let user = format!(
                "[ide.agents]\nprefix = \"{}/none\"\ninstall_on_first_start = false\n\
             [ide.extensions]\nenabled = false\n",
                at.display()
            );
            let (home_arg, config_arg) = (home.to_str().unwrap(), config.to_str().unwrap());
            let start = [
                "start",
                "--home",
                home_arg,
                "--ai-config",
                config_arg,
                "--",
                "env",
            ];
            let seen = agents(at, &user, &start).ok()?;
            let endpoint = resolved("MIOS_AI_ENDPOINT");
            let path = format!("PATH={}/none/npm/bin:", at.display());
            has(&seen, &[&path, &format!("MIOS_AI_ENDPOINT={endpoint}\n")])?;
            let mode = |path: &str| -> Res<u32> {
                Ok(fs::metadata(home.join(path))?.permissions().mode() & 0o777)
            };
            let state = setting(&["ide", "agents", "state"]).as_table().unwrap();
            // A row may name another row's paths instead of its own.
            for paths in state.values().filter(|paths| paths.is_array()) {
                for path in words(paths).iter().filter(|path| path.ends_with('/')) {
                    assert_eq!(mode(path)?, 0o700, "{path}");
                }
            }
            let local = setting(&["ide", "agents", "local"]).as_table().unwrap();
            assert!(!local.is_empty());
            let log = fs::read_to_string(at.join("ai-config.log"))?;
            assert_eq!(log.lines().count(), local.len());
            for (name, flag) in local {
                has(&log, &[flag.as_str().unwrap()])?;
                let client = setting(&["agent_cli", "interaction", "clients", name, "path"]);
                let client = client.as_str().unwrap();
                assert_eq!(mode(client)?, 0o600, "{name}");
                let written: Value = serde_json::from_slice(&fs::read(home.join(client))?)?;
                let model = resolved("MIOS_AI_AGENT_MODEL");
                assert_eq!(
                    (&written["url"], &written["model"]),
                    (&json!(endpoint), &json!(model))
                );
            }
            Ok(())
        },
    ),
    ("the agent hook never keeps the IDE from starting", || {
        let dir = tempfile::tempdir()?;
        let gen = dir.path().join("mios-gen");
        let hook = text("usr/libexec/mios/mios-ide-agents");
        let known = "/usr/libexec/mios/mios-gen /usr/bin/mios-gen";
        assert!(hook.contains(known));
        let hook = hook.replace(known, gen.to_str().unwrap());
        let hook = stand_in(dir.path(), "hook", &hook);
        let run = |line: &str| run(&hook).args(line.split(' ')).done();
        let started = run("start -- echo the IDE")?;
        assert_eq!((started.code, started.out.as_str()), (0, "the IDE\n"));
        assert_eq!(run("plan")?.code, 127);
        stand_in(dir.path(), "mios-gen", "#!/bin/sh\necho \"$*\"\n");
        let asked = run("env --x")?.out;
        assert_eq!(asked, "ide-agents env --root / --runtime --x\n");
        let own = repo().join("usr/libexec/mios/mios-ide-agents");
        assert_ne!(fs::metadata(own)?.permissions().mode() & 0o111, 0);
        Ok(())
    }),
    (
        "the development container installs the shipped agent plan",
        || {
            let dir = tempfile::tempdir()?;
            let (at, bin) = (dir.path(), dir.path().join("bin"));
            let here = |name: &str| at.join(name).display().to_string();
            let shipped = text("usr/share/mios/mios.toml");
            let spaced = regex::Regex::new(r#"(?m)^linux_prefix\s*=\s*"[^"]*""#)?;
            assert_eq!(spaced.find_iter(shipped).count(), 1);
            let own = format!("linux_prefix = \"{}\"", here("cli"));
            write(
                &at.join("mios.toml"),
                &spaced.replace(shipped, own.as_str()),
            );
            let mut script = text("usr/libexec/mios/mios-dev-agents").to_string();
            for (from, to) in [
                ("$EUID == 0 && ", ""),
                ("/usr/share/mios/mios.toml", &here("mios.toml")),
                ("/usr/libexec/mios/mios-mcp-server", "mios-mcp-server"),
                ("/usr/lib/mios/agents", &here("agents")),
            ] {
                assert!(script.contains(from), "{from}");
                script = script.replace(from, to);
            }
            let script = stand_in(at, "dev-agents", &script);
            // Outside the container it stops before it asks for anything.
            let outside = run(&script).done()?;
            assert_eq!((outside.code, outside.err.as_str()), (1, ""));
            let log = "#!/bin/sh\necho \"${0##*/} $*\" >>\"${0%/*}/log\"\n";
            for name in ["dnf5", "git", "gh", "mios-mcp-server"] {
                stand_in(&bin, name, log);
            }
            stand_in(&bin, "rpm", "#!/bin/sh\nexit 1\n");
            let hermes = format!(
            "{log}[ \"$1\" = pip ] || exit 0\nmkdir -p '{0}'\necho >'{0}/hermes'; chmod 755 '{0}/hermes'\n",
            here("agents/.venv/bin")
        );
            stand_in(&at.join("cli/uv/bin"), "uv", &hermes);
            let go = || run(&script).path_first(&bin).env("MIOS_DEVCONTAINER", "1");
            let commands = catalog()
                .iter()
                .map(|row| row["launch_template"].as_str().unwrap());
            for command in commands.map(|template| template.split(' ').next().unwrap()) {
                if command != "gh" {
                    stand_in(&bin, command, "#!/bin/sh\n");
                }
            }
            go().ok()?;
            let did = fs::read_to_string(bin.join("log"))?;
            let mut packages = vec!["gh"];
            for section in ["agent_cli", "agent_cli_build"] {
                for package in words(setting(&["packages", section, "pkgs"])) {
                    if !packages.contains(&package) {
                        packages.push(package);
                    }
                }
            }
            let ai = |key| setting(&["ai", key]).as_str().unwrap();
            has(
                &did,
                &[
                    &format!("dnf5 -y install {}\n", packages.join(" ")),
                    &format!(
                        "fetch -q --depth 1 {} {}\n",
                        ai("hermes_agent_repo"),
                        ai("hermes_agent_ref")
                    ),
                    "mios-mcp-server --agent-cli --install\n",
                ],
            )?;
            fs::remove_file(bin.join("grok"))?;
            go().refused("Missing MiOS development commands: grok")?;
            Ok(())
        },
    ),
    (
        "the native agents start with a prompt and their own runtime",
        || {
            let mut all = names(catalog());
            let heads = setting(&["mcp", "tmux", "workspace", "head", "prompt_args"]);
            for name in ["grok", "cursor-agent"] {
                assert!(all.contains(&name));
                assert_eq!(words(&heads[name]), ["{prompt}"], "{name}");
            }
            let count = all.len();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), count, "two rows share a name");
            let grok = catalog()
                .iter()
                .find(|r| r["name"].as_str() == Some("grok"));
            let cli = setting(&["agent_cli"]);
            let runtime = format!(
                "{}/native/grok-{}/runtime",
                cli["linux_prefix"].as_str().unwrap(),
                cli["native_assets"]["grok"]["version"].as_str().unwrap()
            );
            let env = &grok.unwrap()["env"];
            assert_eq!(env["GROK_AGENT_HOST_RUNTIME_DIR"].as_str(), Some(&*runtime));
            Ok(())
        },
    ),
    (
        "the installed native agents start and are the pinned versions",
        || {
            let cli = setting(&["agent_cli"]);
            let native_dir = Path::new(cli["linux_prefix"].as_str().unwrap()).join("native");
            let agents = ["grok", "cursor-agent"];
            // A broken link counts as installed, and one of the two alone is a failure.
            if !agents
                .iter()
                .any(|a| native_dir.join(a).symlink_metadata().is_ok())
            {
                return skip(format!("no agents in {}", native_dir.display()));
            }
            for name in agents {
                let dir = tempfile::tempdir()?;
                let run = native("mios-agent-relay")
                    .args([
                        "run",
                        "mios-mcp-server",
                        "--launch-agent",
                        name,
                        "--version",
                    ])
                    .env("MIOS_TOML_ROOT", repo())
                    .limit(90);
                let done = tiers(run, dir.path(), "", "").done()?;
                assert_eq!(done.code, 0, "{name}: {done:?}");
                let version = &cli["native_assets"][name]["version"];
                has(&(done.out + &done.err), &[version.as_str().unwrap()])
                    .map_err(|e| format!("{name}: {e}"))?;
            }
            Ok(())
        },
    ),
    (
        "the remote engine forwards what the devcontainers forward",
        || {
            let port = |name| setting(&["ports", name]).as_integer().unwrap();
            let (vendor, moved) = (port("devpod_agent"), port("devpod_agent") + 10_000);
            let (host, user) = (agent_pin(&moved.to_string()), agent_pin("20000"));
            for (host, user, agent) in
                [("", "", vendor), (&host, "", moved), (&host, &user, 20_000)]
            {
                let dir = tempfile::tempdir()?;
                write(&dir.path().join(".devcontainer/devcontainer.json"), "{}");
                let ask = |line: &str| rde(dir.path(), host, user, line);
                let up = "up WORK --dry-run --provider docker --ide code-server";
                let status = as_json(ask("status --json"))?;
                let plan = as_json(ask(&format!("{up} --json")))?;
                for (key, want) in [
                    ("orchestrator", "devpod"),
                    ("engine", "podman"),
                    ("ide", "code-server"),
                ] {
                    assert_eq!((&status[key], &plan[key]), (&json!(want), &json!(want)));
                }
                let forwards = &plan["forward_ports"];
                assert_eq!(&status["forward_ports"], forwards);
                let ports: Vec<i64> = forwards
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(Value::as_i64)
                    .collect();
                assert_eq!(
                    ports.iter().filter(|p| **p == agent).count(),
                    1,
                    "{ports:?}"
                );
                assert!(ports.contains(&port("code_server")));
                for said in [&status, &plan] {
                    assert_eq!(said["devpod_agent_port"], agent);
                }
                // The agent's port is the only one that is not a devcontainer's own.
                let shipped = files(r"^\.devcontainer/(.*/)?devcontainer\.json$");
                assert!(shipped.len() > 1);
                for file in shipped {
                    let own = jsonc(file)["forwardPorts"].clone();
                    let own = own.as_array().unwrap().iter().flat_map(Value::as_i64);
                    let own: Vec<i64> = own.filter(|p| *p != agent).collect();
                    let rest: Vec<i64> = ports.iter().copied().filter(|p| *p != agent).collect();
                    assert_eq!(rest, own, "{file}");
                }
                let command = plan["command"].as_array().unwrap().iter();
                let command: Vec<&str> = command.flat_map(Value::as_str).collect();
                let command = command.join(" ");
                let work = dir.path().display();
                let begins = format!("devpod up {work} --provider docker --ide code-server ");
                assert!(command.starts_with(&begins), "{command}");
                let open: String = ports
                    .iter()
                    .map(|p| format!(" --open localhost:{p}"))
                    .collect();
                assert!(command.ends_with(&open), "{command}");
                assert_eq!(plan["env"]["MIOS_RDE_ORCHESTRATOR"], "devpod");
                assert_eq!(plan["env"]["MIOS_RDE_IDE"], "code-server");
                // What a person reads names the same port.
                has(
                    &ask("status").ok()?,
                    &[&format!("Agent Port:   {agent} (forwarded)")],
                )?;
                let list = format!("Forwarded Ports:  {ports:?} (devpod_agent = {agent})");
                has(&ask(up).ok()?, &[&list])?;
            }
            Ok(())
        },
    ),
    ("the remote engine stops at a bad agent port", || {
        let dir = tempfile::tempdir()?;
        for (tier, why) in [
            (
                agent_pin("65536"),
                "[ports].devpod_agent = 65536 is not a TCP port",
            ),
            (
                "[ports]\ndevpod_agent = \"x\"\n".into(),
                "[ports].devpod_agent = \"x\" is not a TCP port: write an integer from 1 to 65535",
            ),
        ] {
            for line in [
                "status --json",
                "status",
                "up WORK --dry-run --json",
                "up WORK --dry-run",
                "down WORK --dry-run --json",
                "audit --json",
            ] {
                let done = rde(dir.path(), &tier, "", line).done()?;
                assert_eq!((done.code, done.out.as_str()), (1, ""), "{tier}{line}");
                has(&done.err, &[why])?;
            }
        }
        Ok(())
    }),
    (
        "the remote engine takes free tools and a real workspace",
        || {
            let dir = tempfile::tempdir()?;
            let ask = |line: &str| rde(dir.path(), "", "", line);
            let audit = as_json(ask("audit --json"))?;
            assert_eq!(
                (&audit["compliant"], &audit["copyleft_violations"]),
                (&json!(true), &json!(0))
            );
            for (part, name, license) in [
                ("orchestrator", "devpod", "MPL-2.0"),
                ("infrastructure", "OpenTofu", "MPL-2.0"),
                ("ide", "code-server", "MIT"),
            ] {
                let part = &audit[part];
                assert_eq!(
                    (&part["name"], &part["license"]),
                    (&json!(name), &json!(license))
                );
                assert_eq!(part["copyleft_taint"], false);
            }
            for (more, action) in [("", "stop"), (" --destroy", "delete")] {
                let plan = as_json(ask(&format!("down WORK --dry-run --json{more}")))?;
                assert_eq!(plan["action"], action);
                assert_eq!(plan["destroy"], !more.is_empty());
                assert_eq!(plan["command"], json!(["devpod", action, dir.path()]));
            }
            for (line, code, why) in [
                ("up WORK --provider coder", 2, "AGPL"),
                ("up WORK --ide coder", 2, "AGPL"),
                ("tofu terraform apply", 3, "BSL 1.1"),
                ("up WORK/none", 4, "does not exist"),
            ] {
                let done = ask(line).done()?;
                assert_eq!(done.code, code, "{line}: {done:?}");
                has(&done.err, &[why])?;
            }
            // The arguments reach OpenTofu as they are.
            let tofu = "#!/bin/sh\necho \"tofu $*\"\nexit 5\n";
            let tofu = stand_in(dir.path(), "tofu", tofu);
            let own = format!("[rde.opentofu]\nbinary_path = {tofu:?}\n");
            let line = "tofu plan -var env=dev --dry-run";
            let done = rde(dir.path(), &own, "", line).done()?;
            assert_eq!((done.code, done.out.trim()), (5, line));
            // Without OpenTofu the call is only shown.
            let none = dir.path().join("no-tofu");
            let own = format!("[rde.opentofu]\nbinary_path = {none:?}\n");
            let shown = rde(dir.path(), &own, "", line).ok()?;
            let call = line.replacen("tofu", none.to_str().unwrap(), 1);
            has(&shown, &["Simulated", &call])?;
            Ok(())
        },
    ),
    (
        "the booted devcontainer waits for systemd, the default has none",
        || {
            let booted = setting(&["devcontainer", "booted"]);
            let path = |key: &str| booted[key].as_str().unwrap();
            assert_ne!(path("config"), path("default_config"));
            let file = jsonc(path("config"));
            assert_eq!(booted["privileged"].as_bool(), Some(true));
            assert_eq!(
                (&file["privileged"], &file["overrideCommand"]),
                (&json!(true), &json!(false))
            );
            let args = json!(["--entrypoint", path("init_command")]);
            assert_eq!(file["runArgs"], args);
            for key in ["postCreateCommand", "postStartCommand"] {
                let command = file[key].as_str().unwrap();
                for state in ["running", "degraded", "offline", "stopping"] {
                    let dir = tempfile::tempdir()?;
                    let script = format!(
                    "#!/bin/sh\necho \"systemctl $*\" >\"$0.log\"\necho {state}\n[ {state} = running ]\n"
                );
                    let systemctl = stand_in(dir.path(), "systemctl", &script);
                    let done = run("sh")
                        .args(["-c", command])
                        .path_first(dir.path())
                        .done()?;
                    let ready = words(&booted["ready_states"]).contains(&state);
                    assert_eq!(done.code == 0, ready, "{key} {state}: {done:?}");
                    let asked = fs::read_to_string(systemctl.with_extension("log"))?;
                    assert_eq!(asked.trim(), path("ready_command"));
                }
            }
            let default = jsonc(path("default_config"));
            for key in ["privileged", "overrideCommand"] {
                assert!(default.get(key).is_none(), "{key}");
            }
            assert!(!default["runArgs"].to_string().contains("--entrypoint"));
            Ok(())
        },
    ),
    ("the editors use podman for devcontainers", || {
        let pins = setting(&["dotfiles", "vscode", "container_engine"]);
        let path = &pins["settings"]["dev.containers.dockerPath"];
        assert_eq!(
            (pins["engine"].as_str(), path.as_str()),
            (Some("podman"), Some("podman"))
        );
        for editor in ["vscode", "code-server"] {
            let settings = jsonc(&format!(".dotfiles/{editor}/settings.json"));
            for (key, want) in pins["settings"].as_table().unwrap() {
                assert_eq!(settings[key].as_str(), want.as_str(), "{editor} {key}");
            }
        }
        Ok(())
    }),
];

/// Bakes a private copy of the installed code-server and signs in to it.
fn served_fonts() -> Check {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let server = std::env::split_paths(&path).map(|d| d.join("code-server"));
    let faces = ["Regular", "Bold"]
        .map(|w| format!("/usr/share/fonts/geist-nerd/GeistMonoNerdFontMono-{w}.otf"));
    let Some(server) = server.into_iter().find(|p| p.is_file()) else {
        return skip("no code-server");
    };
    if !installed("curl") || !faces.iter().all(|f| Path::new(f).is_file()) {
        return skip("no curl or no baked fonts");
    }
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name).display().to_string();
    let install = server
        .canonicalize()?
        .ancestors()
        .nth(2)
        .unwrap()
        .to_owned();
    run("cp")
        .args([
            "-a",
            "--reflink=auto",
            install.to_str().unwrap(),
            &at("ide"),
        ])
        .limit(300)
        .ok()?;
    let page = at("ide/lib/vscode/out/vs/code/browser/workbench/workbench.html");
    let css = "usr/share/mios/themes/code-server-terminal.css";
    let bake = |verb| miosd("mios-vscode-custom-css").args([verb, "--target", &page, "--css", css]);
    bake("patch").ok()?;
    bake("verify").ok()?;

    /// Ends the server with everything it started.
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let group = format!("-{}", self.0.id());
            Command::new("kill")
                .args(["-KILL", "--", &group])
                .status()
                .ok();
            self.0.wait().ok();
        }
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let origin = format!("http://127.0.0.1:{port}");
    let mut command = Command::new(at("ide/bin/code-server"));
    command
        .args(["--auth", "password", "--bind-addr", &origin[7..]])
        .args([
            "--user-data-dir",
            &at("data"),
            "--disable-telemetry",
            "--disable-update-check",
        ])
        .args([repo()])
        .env_clear()
        .envs([
            ("PATH", path),
            ("HOME", dir.path().into()),
            ("PASSWORD", "parity".into()),
        ])
        .stdout(fs::File::create(at("log"))?)
        .stderr(std::process::Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut server = Server(command.spawn()?);
    let curl = |args: &[&str]| run("curl").args(["-fsS", "--max-time", "30"]).args(args);
    let limit = Instant::now() + Duration::from_secs(120);
    while curl(&[&format!("{origin}/healthz")]).ok().is_err() {
        let log = || fs::read_to_string(at("log")).unwrap_or_default();
        assert!(server.0.try_wait()?.is_none(), "it stopped: {}", log());
        assert!(Instant::now() < limit, "it never answered: {}", log());
        std::thread::sleep(Duration::from_millis(200));
    }

    let home = format!("{origin}/");
    let asked = curl(&["-o", "/dev/null", "-w", "%{redirect_url}", &home]).ok()?;
    has(&asked, &["/login"])?;
    let (login, jar) = (format!("{origin}/login"), at("jar"));
    curl(&["-c", &jar, "-d", "password=parity", &login]).ok()?;
    let seen = curl(&["-b", &jar, "-L", "-w", "\n%{url_effective}", &home]).ok()?;
    let (html, address) = seen.rsplit_once('\n').unwrap();
    let link = regex::Regex::new(r#"<link rel="preload" href="([^"]+)" as="font""#)?;
    let fonts: Vec<&str> = link
        .captures_iter(html)
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    assert_eq!(fonts.len(), faces.len(), "{fonts:?}");
    for (font, face) in fonts.iter().zip(faces) {
        // Only an address on the editor's own origin passes the editor's content policy.
        assert!(!font.contains("//") && !font.contains("{{"), "{font}");
        let base = address.split('?').next().unwrap();
        let folder = &base[..=base.rfind('/').unwrap()];
        let url = match font.strip_prefix('/') {
            Some(font) => format!("{home}{font}"),
            None => format!("{folder}{font}"),
        };
        let file = at("font");
        curl(&["-b", &jar, "-o", &file, &url]).ok()?;
        assert!(fs::read(&file)? == fs::read(&face)?, "{url} is not {face}");
    }
    Ok(())
}

#[test]
fn ide() {
    table(CASES);
}
