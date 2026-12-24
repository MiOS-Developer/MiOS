// AI-hint: Tests of plugins, code runs, generators and recipes agents use, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents.rs, src/mios-rs/mios-tests/src/support.rs, usr/libexec/mios/mios-coderun-session, usr/libexec/mios/mios-shadow-test, usr/share/git-core/templates/hooks/pre-commit.d/10-dgm-bench.sh
use crate::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const CASES: &[Case] = &[
    ("a changed manifest fails its generator's check", || {
        for (tool, variable) in [
            ("mios-ai-manifest-gen", "MIOS_VERB_MANIFEST"),
            ("mios-ai-capabilities-gen", "MIOS_CAPS_OUT"),
        ] {
            let dir = tempfile::tempdir()?;
            let out = dir.path().join("out.json");
            let generate = || {
                miosd(tool)
                    .env("MIOS_TOML", repo().join("usr/share/mios/mios.toml"))
                    .env(variable, &out)
            };
            generate().ok()?;
            let check = || generate().args(["--check"]);
            check().ok()?;
            let written = fs::read_to_string(&out)?;
            let mut fewer: Value = serde_json::from_str(&written)?;
            let first = fewer["data"].as_array_mut().unwrap().remove(0);
            let same_data = serde_json::from_str::<Value>(&written)?.to_string();
            for (changed, why) in [
                (same_data, "bytes differ"),
                (written + "\n\n", "bytes differ"),
                (
                    serde_json::to_string_pretty(&fewer)?,
                    first["name"].as_str().unwrap(),
                ),
            ] {
                fs::write(&out, changed)?;
                check().refused(why)?;
            }
        }
        Ok(())
    }),
    ("a recipe parameter never becomes shell text", || {
        let dir = tempfile::tempdir()?;
        let (layer, marker) = (dir.path().join("mios.toml"), dir.path().join("injected"));
        let hostile = format!("; touch {}; echo 'pwned", marker.display());
        for (recipe, shell, said) in [
            ("echo -n {msg}", false, hostile.clone()),
            ("echo -n {msg} | cat", true, hostile.clone()),
            (
                "echo {msg} | tr 'a-z' 'A-Z'",
                true,
                hostile.to_uppercase() + "\n",
            ),
        ] {
            let table = format!("[recipes.probe]\nargs = [\"msg\"]\nlinux = {recipe:?}\n");
            fs::write(&layer, table)?;
            let report = miosd("mios-os-recipe")
                .args(["--json", "probe", &format!("msg={hostile}")])
                .env("MIOS_TOML", &layer)
                .ok()?;
            let report: Value = serde_json::from_str(&report)?;
            // The command as the shell splits it: the hostile text is one word of its own.
            let ran = report["template"].as_str().unwrap();
            let words = run("bash").args(["-c", &format!("printf '%s\\n' {ran}")]);
            let words = words.ok()?;
            let words: Vec<_> = words.lines().collect();
            match shell {
                false => assert_eq!(words, ["echo", "-n", &hostile]),
                true => {
                    assert_eq!(words[..2], ["/bin/bash", "-c"], "{ran}");
                    assert!(words[2].contains("\"$1\""), "{ran}");
                    assert_eq!(words[3..], ["mios-os-recipe", &hostile], "{ran}");
                }
            }
            assert_eq!(report["exit_code"], 0, "{recipe}");
            assert_eq!(report["stdout"], said, "{recipe}");
            assert!(!marker.exists(), "{recipe} ran its parameter");
        }
        Ok(())
    }),
    ("plugins are listed and started by the mios command", || {
        let root = tempfile::tempdir()?;
        let plugins = root.path().join("usr/libexec/mios/plugins");
        let demo = "# AI-hint: Sample plugin.\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\n";
        write(&plugins.join("plugin-demo.py"), demo);
        // The shipped plugins are such links: the program must start itself, not be read by Python.
        std::os::unix::fs::symlink("/usr/bin/printf", plugins.join("plugin-native.py"))?;
        let mios = |args: &[&str]| {
            native("mios-agent-relay")
                .args(["run", "mios"])
                .args(args)
                .env("MIOS_ROOT", root.path())
        };
        let help = mios(&["--help"]).done()?;
        assert_eq!(help.code, 0);
        has(
            &help.err,
            &["Plugins:", "mios plugin-demo", "Sample plugin."],
        )?;
        assert_eq!(
            mios(&["plugin-demo", "--json"]).ok()?.trim(),
            r#"["--json"]"#
        );
        assert_eq!(mios(&["plugin-native", "%s %s", "a", "b"]).ok()?, "a b");
        Ok(())
    }),
    ("no shipped plugin answers for a greeting", || {
        // `mios hello` is a chat; a plugin of that name would answer instead.
        let shipped: Vec<_> = files("^usr/libexec/mios/plugins/")
            .iter()
            .map(|path| path.rsplit('/').next().unwrap().trim_end_matches(".py"))
            .map(|name| name.trim_start_matches("mios-"))
            .collect();
        assert!(shipped.contains(&"plugin-demo"));
        for word in ["hello", "hi", "hey", "help", "what", "who", "how"] {
            assert!(!shipped.contains(&word), "{word}");
        }
        Ok(())
    }),
    ("the hardware a Wasm guest may touch is listed", || {
        let setting = |key| setting(&["nodes", "hardware_allowlist", key]);
        let numbers = |key| -> Vec<i64> {
            let list = setting(key).as_array().unwrap().iter();
            list.map(|value| value.as_integer().unwrap()).collect()
        };
        let pins = numbers("gpio_pins");
        let read_only = numbers("gpio_read_only_pins");
        assert!(read_only.iter().all(|pin| pins.contains(pin)));
        // Pin 0 and address 0 stay closed.
        assert!(pins.iter().all(|pin| (1..1024).contains(pin)));
        assert!(numbers("i2c_buses").iter().all(|n| (0..256).contains(n)));
        let mut addresses = numbers("i2c_addresses").into_iter();
        assert!(addresses.all(|n| (0x03..=0x77).contains(&n)));
        assert!(setting("max_i2c_transfer_len").as_integer().unwrap() > 0);
        // With an endpoint the table would be read as an inference lane.
        let table = crate::support::setting(&["nodes", "hardware_allowlist"]);
        assert!(table.get("endpoint").is_none());
        lacks(
            text("src/mios-rs/mios-node/src/device.rs"),
            &["\"/dev/mem\""],
        )
    }),
    (
        "the agent daemon answers when nothing behind it works",
        daemon_answers,
    ),
    ("the computer-use tools keep their parameters", || {
        let tools = miosd("mios-computer-use").args(["--openai-tools"]).ok()?;
        let tools: Vec<Value> = serde_json::from_str(&tools)?;
        let whole = json!({"type": "integer", "default": 0});
        let any = |kind: &str| json!({"type": kind});
        let mouse = json!({
            "action": {"type": "string", "enum": ["move", "click", "double_click", "triple_click", "right_click", "middle_click", "press", "release", "drag", "scroll"]},
            "x": any("number"), "y": any("number"),
            "button": {"type": "string", "enum": ["left", "right", "middle"], "default": "left"},
            "delta_x": whole, "delta_y": whole, "display_id": whole,
        });
        let keyboard = json!({
            "action": {"type": "string", "enum": ["type", "press", "key_down", "key_up", "combo"]},
            "text": any("string"), "key": any("string"), "combo": any("string"),
            "keys": {"type": "array", "items": any("string")},
        });
        let screen = json!({
            "display_id": whole,
            "format": {"type": "string", "enum": ["ppm", "png", "jpeg"], "default": "ppm"},
        });
        let wanted = [
            ("screen_observe", screen, json!([])),
            ("mouse_action", mouse, json!(["action"])),
            ("keyboard_action", keyboard, json!(["action"])),
        ];
        assert_eq!(tools.len(), wanted.len());
        for (mut tool, (name, properties, required)) in tools.into_iter().zip(wanted) {
            let tool = &mut tool["function"];
            assert_eq!(
                (&tool["name"], &tool["strict"]),
                (&json!(name), &json!(true))
            );
            let parameters = &mut tool["parameters"];
            for property in parameters["properties"]
                .as_object_mut()
                .unwrap()
                .values_mut()
            {
                let about = property.as_object_mut().unwrap().remove("description");
                assert!(about.is_some_and(|text| text != ""), "{name}: {property}");
            }
            let shape = json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
            assert_eq!(*parameters, shape, "{name}");
        }
        Ok(())
    }),
    ("only a better candidate passes the benchmark gate", || {
        let dir = tempfile::tempdir()?;
        let records = |name: &str, tasks: Value| {
            let path = dir.path().join(name);
            fs::write(&path, tasks.to_string()).unwrap();
            path.display().to_string()
        };
        let task = |name: &str, ok: bool, ms: f64| json!({"task": name, "ok": ok, "cost": 0.01, "latency_ms": ms, "error": !ok && ms > 200.0});
        let base = records(
            "base",
            json!([task("t1", false, 200.0), task("t2", true, 150.0)]),
        );
        let better = records(
            "better",
            json!([task("t1", true, 100.0), task("t2", true, 100.0)]),
        );
        let worse = records(
            "worse",
            json!([task("t1", false, 500.0), task("t2", false, 600.0)]),
        );
        let mut unsafe_one = task("t1", true, 50.0);
        unsafe_one["security_violation"] = true.into();
        let violation = records("violation", json!([unsafe_one, task("t2", true, 50.0)]));

        let hook = "usr/share/git-core/templates/hooks/pre-commit.d/10-dgm-bench.sh";
        let bench = format!("bash {}/tools/lib/miosd.sh mios-bench", repo().display());
        let compare = |command: &str, candidate: &str| {
            let common = ["--baseline", &base, "--k", "1"];
            match command {
                "hook" => run("bash")
                    .args([hook, "--candidate", candidate])
                    .args(common)
                    .env("DGM_BENCH_BIN", &bench),
                _ => miosd("mios-bench").args([command, candidate]).args(common),
            }
        };
        for (command, passed, failed) in [
            ("verify", "[PASS]", "[FAIL]"),
            ("gate", "[PASS]", "[FAIL]"),
            ("score", "[PASS]", "[FAIL]"),
            (
                "hook",
                "Positive delta verified",
                "BLOCKED: candidate regression",
            ),
        ] {
            has(&compare(command, &better).ok()?, &[passed])?;
            for (candidate, why) in [
                (&worse, "Delta utility"),
                (&violation, "Security violation"),
            ] {
                let done = compare(command, candidate).done()?;
                assert_eq!(done.code, 1, "{command}");
                has(&(done.out + &done.err), &[failed, why])?;
            }
        }
        Ok(())
    }),
    (
        "a shadow candidate must answer like the live daemon",
        || {
            let dir = tempfile::tempdir()?;
            let shadow = |args: &[&str]| {
                run("usr/libexec/mios/mios-shadow-test")
                    .args(["--state-file".into(), dir.path().join("metrics.json")])
                    .args(args)
            };
            for (args, wanted) in [
                (&["--help"][..], &["mirror", "validate", "status"][..]),
                (&["mirror", "--help"], &["--live", "--candidate"]),
                (&["validate", "--help"], &["--candidate"]),
                (&["status", "--help"], &["--json"]),
                (
                    &["mirror", "--mock"],
                    &["Parity Score:        100.0%", "Final Verdict:       PASS"],
                ),
            ] {
                has(&shadow(args).ok()?, wanted)?;
            }
            let differs = shadow(&["mirror", "--mock", "--simulate-divergence"]);
            let report = differs.refused("Final Verdict:       FAIL")?;
            has(&report, &["Status code mismatch"])?;
            let journal = || shadow(&["status", "--json"]).ok();
            has(&journal()?, &["\"last_verdict\": \"FAIL\""])?;

            let requests = dir.path().join("requests.json");
            let chat =
                json!({"model": "default", "messages": [{"role": "user", "content": "ping"}]});
            let trace = json!([
                {"method": "GET", "path": "/v1/models"},
                {"method": "POST", "path": "/v1/write", "body": {"payload": "forbidden_write"}},
                {"method": "DELETE", "path": "/v1/models/test-model"},
                {"method": "PUT", "path": "/v1/config", "body": {"timeout": 10}},
                {"method": "POST", "path": "/v1/chat/completions", "body": chat},
            ]);
            fs::write(&requests, trace.to_string())?;
            let mirrored = shadow(&["mirror", "--mock", "--requests", requests.to_str().unwrap()]);
            let blocked = "[GUARD] Blocked state-mutating request:";
            has(
                &mirrored.ok()?,
                &[
                    &format!("{blocked} POST /v1/write"),
                    &format!("{blocked} DELETE /v1/models/test-model"),
                    &format!("{blocked} PUT /v1/config"),
                    "Blocked Mutations:   3 (Filtered by Mutation Guard)",
                    "Mirrored Queries:    2",
                ],
            )?;

            let port = free_port().to_string();
            let validated = shadow(&[
                "validate",
                "--candidate",
                "image:latest",
                "--mock",
                "--port",
                &port,
            ]);
            has(&validated.ok()?, &["VERDICT: PROMOTION_ALLOWED"])?;
            has(&journal()?, &["\"last_verdict\": \"PASS\""])?;
            shadow(&["status", "--clear"]).ok()?;
            has(&journal()?, &["No shadow test runs recorded yet"])
        },
    ),
    ("a code run lives in the home of whoever starts it", || {
        for home in ["operator-home", "service-home"] {
            let runs = CodeRuns::in_home(home);
            runs.session("start", home).ok()?;
            let folder = |key| {
                let shipped = setting(&["paths", key]).as_str().unwrap();
                runs.home
                    .join(shipped.strip_prefix("~/").unwrap())
                    .join(home)
            };
            let project = folder("coderun_workspace_root");
            assert!(project.join(".git").is_dir());
            assert!(folder("coderun_snapshots_root").is_dir());
            assert_eq!(fs::metadata(&project)?.permissions().mode() & 0o777, 0o700);
            assert!(!runs.home.join(".gitconfig").exists());
            assert_eq!(
                runs.git(&project, &["log", "-1", "--format=%an"]),
                "MiOS Snapshot"
            );
            assert!(runs.unit(home).exists() && runs.socket(home).exists());
            runs.session("stop", home).ok()?;
            assert!(!runs.unit(home).parent().unwrap().exists());
            assert!(!runs.socket(home).exists());
        }
        Ok(())
    }),
    (
        "a workspace path with odd characters reaches the container",
        || {
            let runs = CodeRuns::new();
            let root = runs.home.join("custom projects % \"quoted\"");
            let start = runs.session("start", "proof");
            start.env("MIOS_CODERUN_WORKSPACE_ROOT", root).ok()?;
            has(
                &fs::read_to_string(runs.unit("proof"))?,
                &[r#"/custom projects %% \"quoted\"/proof:/work:Z""#],
            )?;
            let units = runs.runtime.join("containers/systemd");
            let name = "mios-coderun-sandbox@.container";
            let shipped =
                text("usr/share/containers/systemd/users/mios-coderun-sandbox@.container");
            write(&units.join(name), shipped);
            let quadlet = Path::new("/usr/libexec/podman/quadlet");
            let made = quadlet.exists().then(|| {
                run(quadlet)
                    .args(["--user", "--dryrun"])
                    .env("XDG_RUNTIME_DIR", &runs.runtime)
                    .env("QUADLET_UNIT_DIRS", &units)
                    .done()
            });
            let made = made.transpose()?;
            runs.session("stop", "proof").ok()?;
            assert!(!runs.unit("proof").exists());
            assert!(units.join(name).exists(), "the shipped unit is not removed");

            let Some(made) = made else {
                return skip("the Quadlet generator is not installed");
            };
            let all = made.out + &made.err;
            if all.contains("unsupported key") {
                return skip(format!("the Quadlet generator is too old: {all}"));
            }
            assert_eq!(made.code, 0, "{all}");
            has(
                &all,
                &[
                    "mios-coderun-sandbox@proof.service",
                    "custom projects %%",
                    "quoted",
                    "--read-only",
                    "--security-opt=no-new-privileges",
                ],
            )?;
            lacks(&all, &["--userns=keep-id"])
        },
    ),
    ("a running code run keeps its workspace", || {
        let runs = CodeRuns::new();
        runs.session("start", "proof").ok()?;
        let before = fs::read(runs.unit("proof"))?;
        runs.session("start", "proof")
            .env("ACTIVE", "1")
            .env("MIOS_CODERUN_WORKSPACE_ROOT", runs.home.join("different"))
            .refused("stop the running session")?;
        assert_eq!(fs::read(runs.unit("proof"))?, before);
        assert!(runs.socket("proof").exists());
        // A stop that failed is no stop.
        let stopped = runs
            .session("stop", "proof")
            .env("STOP_FAILS", "1")
            .done()?;
        assert_ne!(stopped.code, 0);
        lacks(&stopped.out, &["sandbox unit stopped"])?;
        assert!(runs.socket("proof").exists());
        Ok(())
    }),
    ("a code run that cannot start leaves nothing behind", || {
        let runs = CodeRuns::new();
        let failed = runs
            .session("start", "proof")
            .env("EXEC_FAILS", "1")
            .done()?;
        assert_ne!(failed.code, 0);
        has(&fs::read_to_string(&runs.calls)?, &["podman exec"])?;
        assert!(!runs.socket("proof").exists());
        assert!(!runs.unit("proof").parent().unwrap().exists());
        Ok(())
    }),
    ("bad code run names and paths are refused first", || {
        let runs = CodeRuns::new();
        let long = "a".repeat(65);
        for name in ["../escape", "a/b", "-option", "two words", "", &long] {
            assert_eq!(runs.session("start", name).done()?.code, 64, "{name:?}");
        }
        for path in [
            "relative",
            "/tmp/bad\npath",
            "/tmp/bad\rpath",
            "/tmp/volume:option",
        ] {
            let start = runs.session("start", "proof");
            let done = start.env("MIOS_CODERUN_WORKSPACE_ROOT", path).done()?;
            assert_eq!(done.code, 64, "{path:?}");
        }
        assert!(!runs.calls.exists(), "nothing was started");
        Ok(())
    }),
    (
        "a snapshot leaves the work tree and older stashes alone",
        || {
            let runs = CodeRuns::new();
            let project = runs.home.join("coderuns/proof");
            write(&project.join("data"), "initial");
            let git = |args: &[&str]| runs.git(&project, args);
            let stash = || git(&["rev-parse", "refs/stash"]);
            runs.session("snap", "proof").ok()?;
            write(&project.join("old"), "older unrelated data");
            git(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "stash",
                "push",
                "--include-untracked",
                "-m",
                "older",
            ]);
            let old = stash();
            runs.session("snap", "proof").ok()?;
            assert!(!project.join("old").exists());
            assert_eq!(stash(), old, "a clean tree makes no snapshot");

            write(&project.join("data"), "changed");
            write(&project.join("new"), "untracked");
            let before = git(&["status", "--porcelain"]);
            runs.session("snap", "proof").ok()?;
            assert_eq!(git(&["status", "--porcelain"]), before);
            assert_eq!(fs::read_to_string(project.join("data"))?, "changed");
            assert_eq!(fs::read_to_string(project.join("new"))?, "untracked");
            assert_ne!(stash(), old);
            assert!(!runs.home.join(".gitconfig").exists());
            Ok(())
        },
    ),
];

/// `mios-coderun-session` with stand-ins for systemd and podman, in a home of its own.
struct CodeRuns {
    dir: tempfile::TempDir,
    home: PathBuf,
    runtime: PathBuf,
    calls: PathBuf,
}
impl CodeRuns {
    fn new() -> Self {
        Self::in_home("operator-home")
    }
    fn in_home(name: &str) -> Self {
        // The broker's socket is a link to one made here.
        let script = r#"#!/bin/sh
name=${0##*/}
echo "$name $*" >> "$CALLS"
case "$name $*" in
systemctl*is-active*) [ -n "$ACTIVE" ] || exit 3 ;;
systemctl*stop*) [ -z "$STOP_FAILS" ] ;;
podman*) [ -z "$EXEC_FAILS" ] ;;
systemd-run*)
    while [ "$1" != --session ]; do shift; done
    ln "$SOCKET" "$XDG_RUNTIME_DIR/mios-coderun-$2.sock" ;;
esac
"#;
        let dir = tempfile::tempdir().unwrap();
        for program in ["systemctl", "systemd-run", "podman"] {
            stand_in(&dir.path().join("bin"), program, script);
        }
        let [home, runtime, calls] = [name, "runtime", "calls"].map(|name| dir.path().join(name));
        for folder in [&home, &runtime] {
            fs::create_dir(folder).unwrap();
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
        }
        UnixListener::bind(dir.path().join("socket")).unwrap();
        CodeRuns {
            dir,
            home,
            runtime,
            calls,
        }
    }
    fn alone(&self, run: Run) -> Run {
        run.env("HOME", &self.home).env("GIT_CONFIG_NOSYSTEM", "1")
    }
    fn session(&self, action: &str, name: &str) -> Run {
        let dir = self.dir.path();
        let mut session = self
            .alone(run("bash"))
            .args(["usr/libexec/mios/mios-coderun-session", action, name])
            .path_first(&dir.join("bin"))
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("SOCKET", dir.join("socket"))
            .env("CALLS", &self.calls)
            .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"));
        for other in [
            "HOST_TOML",
            "USER_TOML",
            "VENDOR_TOML_D",
            "HOST_TOML_D",
            "USER_TOML_D",
        ] {
            session = session.env(&format!("MIOS_{other}"), dir.join("absent"));
        }
        session
    }
    fn git(&self, project: &Path, args: &[&str]) -> String {
        let git = self.alone(run("git")).dir(project).args(args);
        git.ok().unwrap().trim().into()
    }
    fn unit(&self, name: &str) -> PathBuf {
        let folder = format!("containers/systemd/mios-coderun-sandbox@{name}.container.d");
        self.runtime.join(folder).join("50-mios-session.conf")
    }
    fn socket(&self, name: &str) -> PathBuf {
        self.runtime.join(format!("mios-coderun-{name}.sock"))
    }
}

fn free_port() -> u16 {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    taken.local_addr().unwrap().port()
}

/// Stops the program when the case ends.
struct Started(Child);
impl Drop for Started {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// The daemon as a program, with no model, no launch broker and no window checker.
fn daemon_answers() -> Check {
    let dir = tempfile::tempdir()?;
    let none = dir.path().join("none");
    // Nothing listens on port 1.
    let (port, dead) = (free_port(), "http://127.0.0.1:1");
    let log = fs::File::create(dir.path().join("log"))?;
    let mut command = Command::new("bash");
    command
        .arg(repo().join("tools/lib/miosd.sh"))
        .arg("mios-daemon")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.path())
        .env("MIOS_DAEMON_AGENT_PORT", port.to_string())
        .env("MIOS_DAEMON_STATE_DIR", dir.path().join("state"))
        .env("MIOS_DAEMON_ENDPOINT", dead)
        .env("MIOS_DAEMON_AGENT_ENDPOINT", dead);
    for name in [
        "LAUNCHER_SOCK",
        "DAEMON_CRON_TOML",
        "TOML",
        "HOST_TOML",
        "USER_TOML",
    ] {
        command.env(format!("MIOS_{name}"), &none);
    }
    for keep in ["MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR"] {
        if let Some(value) = std::env::var_os(keep) {
            command.env(keep, value);
        }
    }
    let quiet = command.stdin(Stdio::null()).stdout(Stdio::null());
    let mut daemon = Started(quiet.stderr(log).spawn()?);
    let end = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        if daemon.0.try_wait()?.is_some() || Instant::now() > end {
            return Err(fs::read_to_string(dir.path().join("log"))?.into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    let ask = |request: &str, body: &str| -> Result<(u16, Value), Box<dyn std::error::Error>> {
        let mut link = TcpStream::connect(("127.0.0.1", port))?;
        link.set_read_timeout(Some(Duration::from_secs(20)))?;
        write!(
            link,
            "{request} HTTP/1.0\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
        let mut reply = String::new();
        link.read_to_string(&mut reply)?;
        let (head, body) = reply.split_once("\r\n\r\n").ok_or("no reply")?;
        let mut body: Value = serde_json::from_str(body)?;
        for clock in ["ts", "created"] {
            body.as_object_mut().unwrap().remove(clock);
        }
        Ok((head.split(' ').nth(1).ok_or("no status")?.parse()?, body))
    };
    let error = |why: &str| json!({"error": why});
    let name = "mios-daemon-agent";
    let models =
        json!({"object": "list", "data": [{"id": name, "object": "model", "owned_by": "mios"}]});
    let silence = json!({
        "id": "chatcmpl-daemonagent", "model": name, "object": "chat.completion",
        "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": ""}}],
    });
    let unseen = json!({
        "app": "Two Words", "checked_by": name, "launched": false, "recent_failures": [],
        "verdict": {"presented_to_operator": false, "process_alive": false, "summary": "verifier-missing"},
    });
    let elsewhere = json!({
        "app": "x", "node": "nope", "checked_by": name, "fired": false, "launched": false,
        "error": "no os_control node 'nope' configured ([os_control.nodes.nope].endpoint in /etc/mios)",
    });
    let (chat, launch) = ("POST /v1/chat/completions", "POST /os_control");
    let hello = r#"{"messages": [{"role": "user", "content": "hello"}]}"#;
    for (request, body, status, wanted) in [
        ("GET /v1/models", "", 200, models.clone()),
        ("GET /v1/models/", "", 200, models),
        ("GET /nope", "", 404, error("not found")),
        ("POST /nope", "{}", 404, error("not found")),
        (
            "GET /verify_launch?app=",
            "",
            400,
            error("missing ?app=<name>"),
        ),
        ("GET /verify_launch?app=Two%20Words", "", 200, unseen),
        (chat, "{", 400, error("bad request")),
        (chat, "{}", 200, silence.clone()),
        (chat, hello, 200, silence),
        (launch, "{", 400, error("bad request")),
        (launch, "{}", 400, error("missing 'app'")),
        (
            launch,
            r#"{"action": "close", "app": "x"}"#,
            400,
            error("unsupported action 'close' (only 'launch')"),
        ),
        (launch, r#"{"name": "x", "node": "nope"}"#, 200, elsewhere),
    ] {
        let answer = ask(request, body)?;
        assert_eq!(answer, (status, wanted), "{request} {body}");
    }
    Ok(())
}

#[test]
fn dev_tools() {
    table(CASES);
}
