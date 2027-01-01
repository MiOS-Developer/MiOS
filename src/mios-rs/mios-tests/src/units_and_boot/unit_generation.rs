// AI-hint: Tests: units generated from mios.toml, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, automation/33-generate-quadlets.sh, tools/mios-unit-ref.py
use crate::support::*;
use regex::Regex;
use std::{collections::BTreeSet, fs, path::Path};
use toml::{Table, Value};

const SYSTEM: &str = "usr/lib/systemd/system";
const PHASE: &str = "automation/33-generate-quadlets.sh";

/// The text of a directive, and every line of a repeated one.
fn list(value: Option<&Value>) -> Vec<&str> {
    match value {
        Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).collect(),
        one => one.and_then(Value::as_str).into_iter().collect(),
    }
}
fn shipped(unit: &str) -> &'static str {
    text(&format!("{SYSTEM}/{unit}"))
}

/// The values of a directive in a shipped unit.
fn given(unit: &str, section: &str, key: &str) -> Vec<&'static str> {
    unit_values(shipped(unit), section, key)
}

/// What breaks the contract of the units that set a service up on first boot.
fn firstboot_faults(units: &Table) -> Vec<String> {
    let mut faults = Vec::new();
    // These three run again from a timer until their sentinel file exists.
    let retried = ["mios-ai", "mios-models", "mios-bound-images"];
    for name in [
        "mios-hermes",
        "mios-forge",
        "mios-adguard",
        "mios-webtools",
        "mios-forgejo-runner",
        "hermes-worker",
        "mios-swarm-pack",
        "mios-wsl",
    ]
    .iter()
    .chain(&retried)
    {
        let get = |kind: &str, section: &str, key: &str| {
            let unit = units.get(&format!("{name}-firstboot.{kind}"))?;
            unit.get(section)?.get(key)
        };
        let after = get("service", "Service", "RemainAfterExit").and_then(Value::as_str);
        let env = list(get("service", "Service", "EnvironmentFile"));
        let kind = get("service", "Service", "Type").and_then(Value::as_str);
        let mut need = |good: bool, what: &str| {
            if !good {
                faults.push(format!("{name}: {what}"));
            }
        };
        need(kind == Some("oneshot"), "Type");
        need(after.is_some(), "RemainAfterExit");
        need(env.contains(&"-/etc/mios/install.env"), "EnvironmentFile");
        if retried.contains(name) {
            let mut sentinel = list(get("service", "Unit", "ConditionPathExists"));
            sentinel.retain(|path| path.starts_with('!'));
            let timed = list(get("timer", "Unit", "ConditionPathExists"));
            let runs = get("timer", "Timer", "Unit").and_then(Value::as_str);
            need(after == Some("no"), "stays active, so never retried");
            need(!sentinel.is_empty() && timed == sentinel, "timer sentinel");
            need(runs == Some(&format!("{name}-firstboot.service")), "timer");
            need(get("timer", "Timer", "OnUnitInactiveSec").is_some(), "pace");
        }
    }
    faults
}

const UNITS: &str = r#"
[units."a.service"]
base = "once"
[units."a.service".Unit]
Description = "A"
[units."a.service".Service]
ExecStart = "/bin/true"
[units."b.timer"]
extends = "often"
[units."b.timer".Timer]
OnCalendar = "@base"
RandomizedDelaySec = "${MIOS_K3S_DELAY}"
[unit_bases.once.Service]
Type = "oneshot"
[unit_bases.often.Timer]
OnCalendar = "hourly"
[k3s]
delay = 5
"#;
/// Runs the phase on a small tree. Stands in for the compiled generator: it notes its environment and marks each unit.
struct Phase(tempfile::TempDir);
impl Phase {
    fn new(migration: &str, more: &str) -> Phase {
        let tree = tempfile::tempdir().unwrap();
        let toml = format!("[migration]\n{migration}\n{UNITS}{more}");
        write(&tree.path().join("usr/share/mios/mios.toml"), &toml);
        let stub = format!(
            "#!/bin/bash\nenv > {0}/ran\necho \"$*\" >> {0}/ran\n[ ! -e {0}/fail ] || exit 1\nto=$MIOS_ROOT/{SYSTEM}\nmkdir -p $to\nfor unit in a.service b.timer; do echo compiled > $to/$unit; done\n",
            tree.path().display()
        );
        stand_in(tree.path(), "generator", &stub);
        write(&tree.path().join("out/a.service"), "# hand edit\n");
        Phase(tree)
    }
    fn at(&self, name: &str) -> std::path::PathBuf {
        self.0.path().join(name)
    }
    fn run(&self) -> Run {
        run("bash")
            .args([PHASE, "--units-only"])
            .env("MIOS_ROOT", self.0.path())
            .env("MIOS_UNIT_DEST", self.at("out"))
            .env("MIOS_UNIT_GEN_BIN", self.at("generator"))
            .env("MIOS_PORTS_HERMES", "1")
    }
    fn unit(&self, name: &str) -> String {
        fs::read_to_string(self.at("out").join(name)).unwrap_or_default()
    }
}
const PYTHON_SERVICE: &str =
    "[Unit]\nDescription=A\n\n[Service]\nType=oneshot\nExecStart=/bin/true\n";
const PYTHON_TIMER: &str = "[Timer]\nOnCalendar=hourly\nRandomizedDelaySec=5\n";

const CASES: &[Case] = &[
    ("the generator crate refuses unwrap and panic", || {
        let read = |path: &str| text(path).parse::<Table>().unwrap();
        let lints = &read("tools/native/Cargo.toml")["workspace"]["lints"]["clippy"];
        for lint in ["unwrap_used", "panic"] {
            assert_eq!(lints[lint].as_str(), Some("deny"), "{lint}");
        }
        let own = read("tools/native/mios-unit-gen/Cargo.toml");
        assert_eq!(own["lints"]["workspace"].as_bool(), Some(true));
        Ok(())
    }),
    ("sockets listen on ports from the settings", || {
        let ports = setting(&["ports"]);
        let port = Regex::new(r"^\$\{MIOS_NETWORK_\w+:-[\d.]+\}:\$\{MIOS_PORTS_(\w+):-(\d+)\}$")?;
        let mut seen = BTreeSet::new();
        for file in files(&format!(
            r"^{SYSTEM}/([^/]*\.socket|cockpit\.socket\.d/.*\.conf)$"
        )) {
            for listen in unit_values(text(file), "Socket", "ListenStream") {
                if listen.is_empty() || listen.starts_with('/') {
                    continue;
                }
                let found = port.captures(listen).ok_or(format!("{file}: {listen}"))?;
                let key = found[1].to_lowercase();
                assert_eq!(found[2], ports[&key].to_string(), "{file}: {key}");
                seen.insert(key);
            }
        }
        for key in ["cockpit", "cockpit_link", "cockpit_internal"] {
            assert!(seen.contains(key), "{key}");
        }
        assert!(!port.is_match("0.0.0.0:9090") && !port.is_match("9090"));
        // The empty value first drops the port of the packaged socket.
        assert_eq!(
            given("cockpit.socket.d/listen.conf", "Socket", "ListenStream")[0],
            ""
        );
        Ok(())
    }),
    ("agent services take their ports from the settings", || {
        assert_eq!(
            setting(&["ports", "finetune_serve"]),
            setting(&["finetune", "serve_port"])
        );
        let bare = Regex::new(r"^\w*PORT\w*=\d{4,5}$")?;
        assert!(bare.is_match("X_PORT=9223") && !bare.is_match("X_PORT=${MIOS_PORTS_X:-9223}"));
        for (unit, name, key) in [
            (
                "mios-opencode-gateway",
                "MIOS_PORTS_OPENCODE_GATEWAY",
                "opencode_gateway",
            ),
            (
                "mios-hermes-browser-worker",
                "HERMES_BROWSER_CDP_PORT",
                "chrome_cdp_worker",
            ),
            (
                "mios-finetune-serve",
                "MIOS_FINETUNE_SERVE_PORT",
                "finetune_serve",
            ),
            ("hermes-worker", "API_SERVER_PORT", "hermes"),
        ] {
            let default = setting(&["ports", key]);
            let wanted = format!("{name}=${{MIOS_PORTS_{}:-{default}}}", key.to_uppercase());
            let given = unit_values(
                shipped(&format!("{unit}.service")),
                "Service",
                "Environment",
            );
            assert!(given.contains(&wanted.as_str()), "{unit}: {wanted}");
            assert!(!given.iter().any(|v| bare.is_match(v)), "{unit}: {given:?}");
            let service = setting(&["units", &format!("{unit}.service"), "Service"]);
            let mut declared = service.as_table().unwrap().iter();
            assert!(
                declared.any(|(k, v)| k.starts_with("Environment")
                    && list(Some(v)).contains(&wanted.as_str())),
                "mios.toml {unit}: {wanted}"
            );
        }
        has(
            shipped("hermes-worker.service"),
            &["${MIOS_PORTS_CHROME_CDP_WORKER:-"],
        )
    }),
    ("first-boot units run once, or again until done", || {
        let units = setting(&["units"]).as_table().unwrap();
        assert_eq!(firstboot_faults(units), [""; 0]);
        type Break = fn(&mut Table);
        let breaks: [(&str, Break); 4] = [
            ("mios-wsl: EnvironmentFile", |units| {
                let service = &mut units["mios-wsl-firstboot.service"]["Service"];
                service.as_table_mut().unwrap().remove("EnvironmentFile");
            }),
            ("mios-bound-images: timer", |units| {
                units.remove("mios-bound-images-firstboot.timer");
            }),
            ("mios-models: timer sentinel", |units| {
                units["mios-models-firstboot.timer"]["Unit"]["ConditionPathExists"] = "!/x".into();
            }),
            ("mios-ai: stays active, so never retried", |units| {
                units["mios-ai-firstboot.service"]["Service"]["RemainAfterExit"] = "yes".into();
            }),
        ];
        for (fault, broken) in breaks {
            let mut units = units.clone();
            broken(&mut units);
            assert!(firstboot_faults(&units).contains(&fault.into()), "{fault}");
        }
        Ok(())
    }),
    ("every shipped drop-in is declared", || {
        // The generator's own inventory leaves drop-ins of scopes out.
        for (table, dir) in [("units", SYSTEM), ("user_units", "usr/lib/systemd/user")] {
            let declared = setting(&[table]).as_table().unwrap().keys();
            let declared: BTreeSet<&str> = declared
                .map(String::as_str)
                .filter(|k| k.contains(".d/"))
                .collect();
            let shipped = files(&format!(r"^{dir}/[^/]+\.d/[^/]+\.conf$"));
            let shipped = shipped.iter().map(|f| &f[dir.len() + 1..]).collect();
            assert_eq!(declared, shipped, "{table}");
        }
        let user = &["user_units", "tmux-spawn-.scope.d/10-mios-oom.conf"];
        assert!(setting(user).is_table());
        Ok(())
    }),
    ("the WSL units fall back to a script that ships", || {
        for name in ["wsl-init", "wsl-early"] {
            let starts = given(&format!("mios-{name}.service"), "Service", "ExecStart");
            has(starts[0], &[&format!("exec /usr/libexec/mios/{name}'")])?;
            run("bash")
                .args(["-n", &format!("usr/libexec/mios/{name}")])
                .ok()?;
        }
        Ok(())
    }),
    ("the Quadlet build phase generates the units", || {
        let wanted = "33-generate-quadlets.sh";
        let phases = text("usr/share/mios/mios.toml").lines();
        let ours: Vec<&str> = phases.filter(|l| l.contains("script = \"33")).collect();
        assert_eq!(ours.len(), 1, "{ours:?}");
        has(
            ours[0],
            &["ordinal = \"33\"", "name = \"generate-quadlets\"", wanted],
        )?;
        assert_eq!(files(r"^automation/.*generate-units"), [""; 0]);
        // Run by every build, not only with --units-only.
        has(text(PHASE), &["\ngenerate_units\n"])?;
        // The compiled generator renders every family as shipped.
        assert_eq!(
            setting(&["migration", "use_rust_unit_gen"]).as_bool(),
            Some(true)
        );
        for family in [
            "services", "timers", "sockets", "paths", "mounts", "slices", "targets", "others",
        ] {
            let on = setting(&["migration", "unit_families", family]);
            assert_eq!(on.as_bool(), Some(true), "{family}");
        }
        Ok(())
    }),
    ("the drift check ignores the caller's settings", || {
        let gate = text("automation/98-drift-checks.sh");
        assert_eq!(
            gate.matches("\n    _run_check check_units_generated\n")
                .count(),
            1
        );
        assert_eq!(gate.matches("\ncheck_units_generated() {").count(), 1);
        let body = gate.split("\ncheck_units_generated() {").nth(1).unwrap();
        let body = body.split("\n}\n").next().unwrap();
        let dir = tempfile::tempdir()?;
        const TWINS: &str = "tools/check-unit-duplicates.sh";
        let root = dir.path().display();
        let script = format!(
            "ROOT='{root}'\n_violation() {{ echo \"VIOLATION $*\"; }}\n_violations_from() {{ echo \"VIOLATION $*\"; }}\n_unit_gen_bin() {{ [ -x \"$BIN\" ] && echo \"$BIN\"; }}\ncheck() {{{body}\n}}\ncheck"
        );
        let check = || {
            let run = run("bash")
                .args(["-c", &script])
                .env("MIOS_PORTS_HERMES", "1");
            run.env("BIN", dir.path().join("generator")).ok()
        };
        has(&check()?, &["VIOLATION", "mios-unit-gen is not built"])?;
        let stub = |end: &str| {
            let body = format!("#!/bin/sh\necho \"$*\"\nenv\n{end}\n");
            stand_in(dir.path(), "generator", &body);
        };
        stub("exit 0");
        let missing = format!("{TWINS} is missing");
        has(&check()?, &["VIOLATION", &missing])?;
        stand_in(dir.path(), TWINS, text(TWINS));
        let shipped = dir.path().join("usr/share/mios/systemd/a.service");
        write(&shipped, "[Unit]\n");
        let twin = dir.path().join("usr/lib/systemd/system/a.service");
        write(&twin, "[Unit]\n");
        lacks(&check()?, &["VIOLATION"])?;
        write(&twin, "[Unit]\n# edited\n");
        has(
            &check()?,
            &["VIOLATION", "diverged unit copies: usr/share/mios/systemd/a.service != usr/lib/systemd/system/a.service"],
        )?;
        write(&twin, "[Unit]\n");
        stub("echo DRIFTED x.timer; exit 1");
        let said = check()?;
        has(
            &said,
            &[
                "VIOLATION",
                &format!("--check --root {root}"),
                "DRIFTED x.timer",
            ],
        )?;
        lacks(&said, &["MIOS_PORTS_HERMES"])
    }),
    ("the build replaces a hand-edited unit", || {
        let phase = Phase::new("use_rust_unit_gen = true", "");
        phase.run().ok()?;
        for unit in ["a.service", "b.timer"] {
            assert_eq!(phase.unit(unit), "compiled\n");
        }
        let ran = fs::read_to_string(phase.at("ran"))?;
        has(&ran, &["--write"])?;
        lacks(&ran, &["MIOS_PORTS_HERMES"])
    }),
    (
        "unit families go back to Python together or one by one",
        || {
            let phase = Phase::new("use_rust_unit_gen = false", "");
            phase.run().env("MIOS_UNIT_GEN_BIN", "/absent").ok()?;
            assert_eq!(phase.unit("a.service"), PYTHON_SERVICE);
            assert_eq!(phase.unit("b.timer"), PYTHON_TIMER);
            assert!(!phase.at("ran").exists());

            let phase = Phase::new("unit_families = { timers = false }", "");
            phase.run().ok()?;
            assert_eq!(phase.unit("a.service"), "compiled\n");
            assert_eq!(phase.unit("b.timer"), PYTHON_TIMER);
            Ok(())
        },
    ),
    ("a failed generator does not fall back to Python", || {
        let phase = Phase::new("", "");
        write(&phase.at("fail"), "");
        phase.run().refused("")?;
        assert!(phase.at("ran").exists(), "refused before the generator ran");
        assert_eq!(
            phase.unit("a.service") + &phase.unit("b.timer"),
            "# hand edit\n"
        );
        let installed =
            ["/usr/bin", "/usr/libexec/mios"].map(|d| Path::new(d).join("mios-unit-gen"));
        if installed.iter().any(|bin| bin.exists()) {
            return skip("an installed mios-unit-gen would be used");
        }
        let missing = phase.run().env("MIOS_UNIT_GEN_BIN", "/absent");
        missing.refused("use_rust_unit_gen").map(drop)
    }),
    ("the Python renderer refuses what it cannot resolve", || {
        let unit = |body: &str| format!("[units.\"c.timer\"]\n{body}\n");
        for (body, why) in [
            (
                unit("Unit.Description = \"x ${MIOS_NOT_A_NAME}\""),
                "refusing to guess c.timer",
            ),
            (unit("base = \"nope\""), "unknown unit base nope"),
            (unit("extends = \"nope\""), "unknown unit base nope"),
            (
                unit("Timer.OnCalendar = \"@base\""),
                "without a matching base",
            ),
        ] {
            let phase = Phase::new("unit_families = { timers = false }", &body);
            phase.run().refused(why)?;
            assert_eq!(phase.unit("c.timer"), "");
        }
        let empty = tempfile::tempdir()?;
        let plan = run("python3").args(["tools/mios-unit-ref.py", "plan", "--root"]);
        plan.args([empty.path()]).refused("mios.toml").map(drop)
    }),
];
#[test]
fn cases() {
    table(CASES);
}
