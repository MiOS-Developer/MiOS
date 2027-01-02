// AI-hint: Tests: generated units, Quadlets and their addresses, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, automation/34-render-quadlets.sh, automation/98-drift-checks.sh, usr/libexec/mios/mios-hermes-browser
use crate::support::*;
use regex::Regex;
use std::{collections::BTreeSet, error::Error, fs};

const LOOPBACK: &str = "${MIOS_NETWORK_LOOPBACK:-127.0.0.1}";
const SYSTEM: &str = "usr/lib/systemd/system";
const QUADLETS: &str = "usr/share/containers/systemd";

/// A unit without its comments.
fn body(unit: &str) -> String {
    let lines = unit.lines().filter(|line| !line.trim().starts_with('#'));
    lines.map(|line| format!("{line}\n")).collect()
}
fn system_unit(name: &str) -> String {
    body(text(&format!("{SYSTEM}/{name}")))
}
/// The Quadlets this checkout builds, in a scratch folder.
fn built_quadlets() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let out = tempfile::tempdir()?;
    native("mios-gen")
        .args(["pod-quadlets", "--root"])
        .args([repo()])
        .env("MIOS_POD_OUT", out.path())
        .ok()?;
    Ok(out)
}
fn names(value: Option<&toml::Value>) -> Vec<&str> {
    let list = value.and_then(|v| v.as_array()).into_iter().flatten();
    list.filter_map(|v| v.as_str()).collect()
}

/// Lines that spell out an address or a browser port instead of naming the setting.
fn literals(unit: &str) -> Vec<String> {
    let float = Regex::new(r"\$\{MIOS_[A-Z0-9_]+:-[^}]*\}").unwrap();
    let literal = Regex::new(
        r"\b\d{1,3}(\.\d{1,3}){3}\b|localhost:\d{4,5}\b|^Environment=\w*CDP_PORT=\d+\s*$|\b922[23]\b",
    )
    .unwrap();
    let (unit, mut found) = (body(unit), Vec::new());
    for line in unit.lines().filter(|l| !l.starts_with("Description=")) {
        if literal.is_match(&float.replace_all(line, "")) {
            found.push(line.to_string());
        }
    }
    found
}

fn specifiers(unit: &str) -> Vec<&str> {
    let pattern = Regex::new("%[a-zA-Z%]").unwrap();
    let mut found: Vec<&str> = pattern.find_iter(unit).map(|m| m.as_str()).collect();
    found.sort_unstable();
    found
}

/// Template units that are not declared as such, or whose instances the preset does not enable.
fn template_problems(templates: &toml::Table, preset: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, spec) in templates {
        let flag = |key| spec.get(key).and_then(|v| v.as_bool()) == Some(true);
        let Some((stem, kind)) = name.split_once("@.").filter(|_| flag("template")) else {
            problems.push(format!("{name} is not a template"));
            continue;
        };
        for instance in names(spec.get("instances")) {
            let line = format!("enable {stem}@{instance}.{kind}");
            if flag("enable") && !preset.lines().any(|l| l == line) {
                problems.push(format!("preset lacks {line}"));
            }
        }
    }
    problems
}

/// What a rootless per-user Quadlet must not do.
fn user_scope_problems(unit: &str) -> Vec<&'static str> {
    let sets = |section, key, value| unit_values(unit, section, key) == [value];
    let absent = |key| unit_values(unit, "Container", key).is_empty();
    let rules = [
        ("target", sets("Install", "WantedBy", "default.target")),
        ("privileged", absent("Privileged")),
        ("capability", absent("AddCapability")),
        ("unlabelled", absent("SecurityLabelDisable")),
        ("system user", sets("Unit", "ConditionUser", "!@system")),
    ];
    let broken = rules.iter().filter(|rule| !rule.1);
    broken.map(|rule| rule.0).collect()
}

/// Runs the image build's Quadlet step on one generated unit; the stand-in renderer rewrites it or not.
fn render_step(mode: &str, host: &str, rewrite: bool) -> Result<Done, Box<dyn Error>> {
    let mut shipped = files("^(automation|tools)/lib/");
    shipped.extend([
        "automation/34-render-quadlets.sh",
        "usr/lib/mios/log.sh",
        "VERSION",
    ]);
    let dir = tree(&shipped);
    let root = dir.path();
    write(
        &root.join("usr/share/mios/mios.toml"),
        "[build.quadlet_render]\ngenerated_marker = \"DO NOT EDIT -- regenerate via\"\ngenerated_dirs = [\"/usr/share/containers/systemd\"]\ngenerated_mode = \"report\"\n",
    );
    write(
        &root.join("etc/mios/mios.toml"),
        &format!("[build.quadlet_render]\n{host}\n"),
    );
    let unit = root.join(QUADLETS).join("mios-a.container");
    write(
        &unit,
        "# DO NOT EDIT -- regenerate via x\n[Container]\nPort=${MIOS_PORTS_A}\n",
    );
    let edit = format!("sed -i 's/^Port=.*/Port=80/' '{}'", unit.display());
    let script = format!("#!/bin/sh\n{}\n", if rewrite { &edit } else { "true" });
    let renderer = stand_in(root, "renderer", &script);
    let mut step = run("bash")
        .args([root.join("automation/34-render-quadlets.sh")])
        .env("MIOS_RENDER_QUADLETS_BIN", renderer)
        .env("MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE", root.join("store"));
    if !mode.is_empty() {
        step = step.env("MIOS_BUILD_QUADLET_RENDER_GENERATED_MODE", mode);
    }
    step.done()
}

/// Settings a unit uses that nothing hands it at run time, or that no setting produces.
fn unbacked(unit: &str, produced: &BTreeSet<&str>) -> Vec<String> {
    let (unit, mut problems) = (body(unit), Vec::new());
    let used =
        Regex::new(r"(?m)^\s*(?:Exec\w*|Environment|Listen\w+|Label|PublishPort|Annotation)=.*$")
            .unwrap();
    let name = Regex::new(r"\$\{?(MIOS_[A-Z0-9_]+)").unwrap();
    let backing =
        Regex::new(r"(?m)^\s*EnvironmentFile=-?/etc/mios/(userenv\.sh|install\.env)\s*$").unwrap();
    // The image build fills in ports and addresses, so only the rest needs the file.
    let baked = Regex::new("^MIOS_(PORTS?_|NETWORK_)").unwrap();
    for line in used.find_iter(&unit) {
        for found in name.captures_iter(line.as_str()) {
            if !produced.contains(&found[1]) {
                problems.push(format!("nothing produces {}", &found[1]));
            }
            if !baked.is_match(&found[1]) && !backing.is_match(&unit) {
                problems.push(format!("no EnvironmentFile for {}", &found[1]));
            }
        }
    }
    problems
}

/// Where a retired unit still lingers.
fn leftovers(doc: &toml::Table, units: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let has = |path: [&str; 2], name| {
        let table = doc.get(path[0]);
        let table = if path[1].is_empty() {
            table
        } else {
            table.and_then(|t| t.get(path[1]))
        };
        table.is_some_and(|t| t.get(name).is_some())
    };
    for name in ["mios-code-server", "mios-llm-heavy-alt"] {
        for path in [["containers", ""], ["quadlets", "enable"]] {
            if has(path, name) {
                found.push(format!("{path:?} {name}"));
            }
        }
        for (pod, spec) in doc
            .get("pods")
            .and_then(|p| p.as_table())
            .into_iter()
            .flatten()
        {
            if names(spec.get("members")).contains(&name) {
                found.push(format!("pod {pod} {name}"));
            }
        }
        // The unit itself or its drop-in folder.
        let file = format!("/{name}.");
        let left = units.iter().filter(|path| path.contains(&file));
        found.extend(left.map(|path| path.to_string()));
    }
    found
}

const CASES: &[Case] = &[
    (
        "shipped units name their addresses instead of spelling them out",
        || {
            for unit in [
                "hermes-worker.service",
                "hermes-dashboard.service",
                "mios-hermes-browser.service",
                "mios-hermes-browser-worker.service",
                "mios-opencode-gateway.service",
                "mios-cockpit-link.socket",
                "cockpit.socket.d/listen.conf",
            ] {
                assert_eq!(literals(&system_unit(unit)), [""; 0], "{unit}");
            }
            has(
                &system_unit("mios-opencode-gateway.service"),
                &[&format!("Environment=MIOS_OPENCODE_HOST={LOOPBACK}\n")],
            )?;
            for bad in [
                "Environment=SEARXNG_URL=http://localhost:8888",
                "Environment=HERMES_BROWSER_CDP_PORT=9333",
                "ExecStart=x --port 9223",
                "ExecStart=x --host 127.0.0.1 \\",
                "ListenStream=0.0.0.0:9090",
            ] {
                assert_eq!(literals(bad), [bad]);
            }
            assert!(literals(&format!("# 127.0.0.1\nExecStart=x --host {LOOPBACK}")).is_empty());
            Ok(())
        },
    ),
    ("web tool Quadlets name the loopback address", || {
        let out = built_quadlets()?;
        for name in [
            "webtools-crawl4ai",
            "webtools-firecrawl-api",
            "webtools-firecrawl-worker",
            "searxng",
        ] {
            let unit = body(&fs::read_to_string(
                out.path().join(format!("mios-{name}.container")),
            )?);
            has(&unit, &[LOOPBACK])?;
            lacks(&unit.replace(LOOPBACK, ""), &["127.0.0.1"])?;
            if name == "webtools-crawl4ai" {
                let port = setting(&["ports", "crawl4ai_internal"]);
                has(
                    &unit,
                    &[&format!(
                        "${{MIOS_PORTS_CRAWL4AI_INTERNAL:-{port}}}/healthz"
                    )],
                )?;
                lacks(&unit, &["localhost:11235/"])?;
            }
        }
        Ok(())
    }),
    (
        "both agent browsers take their debug port from the settings",
        || {
            for (unit, key, default) in [
                ("mios-hermes-browser.service", "chrome_cdp", 9222),
                (
                    "mios-hermes-browser-worker.service",
                    "chrome_cdp_worker",
                    9223,
                ),
            ] {
                assert_eq!(setting(&["ports", key]).as_integer(), Some(default));
                let line = format!(
                    "HERMES_BROWSER_CDP_PORT=${{MIOS_PORTS_{}:-{default}}}",
                    key.to_uppercase()
                );
                assert!(unit_values(&system_unit(unit), "Service", "Environment").contains(&&*line));
            }
            Ok(())
        },
    ),
    (
        "the browser launcher asks the port it was given, else the shipped one",
        || {
            let dir = tempfile::tempdir()?;
            stand_in(dir.path(), "curl", "#!/bin/sh\nfor url; do :; done\ncase $url in *:$UP/json/version) printf 200;; *) printf 000;; esac\n");
            let status = |up: &str| {
                run("bash")
                    .args(["usr/libexec/mios/mios-hermes-browser", "status"])
                    .path_first(dir.path())
                    .env("UP", up)
                    .env("HERMES_BROWSER_PROFILE_DIR", dir.path().join("profile"))
                    .env("HERMES_BROWSER_LOG", dir.path().join("log"))
            };
            let shipped = setting(&["ports", "chrome_cdp"]).to_string();
            has(
                &status(&shipped).ok()?,
                &[&format!("CDP up on 127.0.0.1:{shipped}")],
            )?;
            let set = |up| status(up).env("MIOS_PORTS_CHROME_CDP", "7001");
            set("7001").ok()?;
            set("7002").env("HERMES_BROWSER_CDP_PORT", "7002").ok()?;
            set("7002")
                .refused("CDP not responding on 127.0.0.1:7001")
                .map(drop)
        },
    ),
    (
        "the swarm worker template keeps its instance placeholders",
        || {
            let spec = setting(&["containers", "mios-llm-worker@"]);
            assert_eq!(spec["template"].as_bool(), Some(true));
            assert!(names(spec.get("instances")).is_empty());
            let sections = spec.as_table().unwrap().values().filter(|v| v.is_table());
            let declared: String = sections.map(|v| v.to_string()).collect();
            let unit =
                fs::read_to_string(built_quadlets()?.path().join("mios-llm-worker@.container"))?;
            assert!(specifiers(&declared).contains(&"%i"));
            assert_eq!(specifiers(&body(&unit)), specifiers(&declared));
            has(&unit, &["EnvironmentFile=/run/mios/swarm/%i.env"])
        },
    ),
    (
        "the preset enables every declared instance of a template unit",
        || {
            let shipped = setting(&["unit_templates"]).as_table().unwrap();
            let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
            assert_eq!(template_problems(shipped, preset), [""; 0]);
            assert_eq!(names(shipped["user@.service"].get("instances")), ["1000"]);
            for (spec, why) in [
                (
                    "template = true\nenable = true\ninstances = [\"1000\"]",
                    "preset lacks enable user@1000.service",
                ),
                ("instances = [\"1000\"]", "user@.service is not a template"),
            ] {
                let bad = format!("[\"user@.service\"]\n{spec}").parse()?;
                assert_eq!(template_problems(&bad, "enable foo.service\n"), [why]);
            }
            Ok(())
        },
    ),
    ("per-user Quadlets stay rootless", || {
        let sandbox = text("usr/share/containers/systemd/users/mios-coderun-sandbox@.container");
        assert!(user_scope_problems(sandbox).is_empty());
        for (from, to, why) in [
            ("default.target", "multi-user.target", "target"),
            ("[Container]", "[Container]\nPrivileged=true", "privileged"),
            (
                "[Container]",
                "[Container]\nAddCapability=ALL",
                "capability",
            ),
            (
                "[Container]",
                "[Container]\nSecurityLabelDisable=true",
                "unlabelled",
            ),
            ("ConditionUser=!@system", "", "system user"),
        ] {
            assert_eq!(user_scope_problems(&sandbox.replace(from, to)), [why]);
        }
        let out = built_quadlets()?;
        let built = fs::read_dir(out.path().join("users"))?.map(|entry| entry.unwrap().path());
        let mut units: Vec<String> = built
            .map(|path| fs::read_to_string(path).unwrap())
            .collect();
        assert!(!units.is_empty());
        let shipped = files("^usr/share/containers/systemd/users/.*container$");
        units.extend(shipped.iter().map(|path| text(path).to_string()));
        units
            .iter()
            .try_for_each(|unit| lacks(&body(unit), &["multi-user.target"]))
    }),
    ("the per-user preset enables only units that ship", || {
        let preset = text("usr/lib/systemd/user-preset/90-mios.preset");
        let enabled = preset
            .lines()
            .filter_map(|line| line.strip_prefix("enable "));
        let missing = |unit: &&str| !repo().join("usr/lib/systemd/user").join(unit).is_file();
        assert!(enabled.clone().count() > 5);
        assert_eq!(enabled.filter(missing).collect::<Vec<_>>(), [""; 0]);
        Ok(())
    }),
    (
        "the build step counts generated units it rewrote, and can refuse them",
        || {
            let shipped = setting(&["build", "quadlet_render"]);
            assert!(
                ["off", "report", "enforce"].contains(&shipped["generated_mode"].as_str().unwrap())
            );
            assert!(!shipped["generated_marker"].as_str().unwrap().is_empty());
            assert!(!names(shipped.get("generated_dirs")).is_empty());
            let count = "rewritten by the deploy-time pass:";
            // A host file that sets one key keeps the shipped marker and folders.
            let host = "generated_mode = \"enforce\"";
            for (mode, host, rewrite, passes, says) in [
                ("", "", true, true, "1 of 1"),
                ("report", "", true, true, "1 of 1"),
                ("report", "", false, true, "0 of 1"),
                ("enforce", "", true, false, "float the values at generation"),
                ("enforce", "", false, true, "0 of 1"),
                (
                    "enforce",
                    host,
                    true,
                    false,
                    "float the values at generation",
                ),
                ("off", "", true, true, ""),
            ] {
                let done = render_step(mode, host, rewrite)?;
                let all = done.out + &done.err;
                assert_eq!(done.code == 0, passes, "{mode} {rewrite}: {all}");
                has(&all, &[says])?;
                assert_eq!(all.contains(count), mode != "off", "{all}");
            }
            Ok(())
        },
    ),
    ("a unit that uses a setting gets it at run time", || {
        let baseline = text("usr/share/mios/reference/env-baseline.txt");
        let produced: BTreeSet<&str> = baseline
            .lines()
            .filter_map(|l| Some(l.split_once('=')?.0))
            .collect();
        assert!(produced.len() > 100);
        let units = files(
            r"^(usr/lib/systemd/system|usr/share/containers/systemd|etc/systemd/system)/.*\.(service|socket|container|timer|path|pod|volume|network)$",
        );
        let units = units
            .iter()
            .map(|path| (path, unbacked(text(path), &produced)));
        let bad: Vec<_> = units.filter(|(_, problems)| !problems.is_empty()).collect();
        assert!(bad.is_empty(), "{bad:?}");
        Ok(())
    }),
    (
        "the drift check refuses a setting that is unbacked or that nothing produces",
        || {
            let produced = BTreeSet::from(["MIOS_X", "MIOS_PORTS_X"]);
            assert!(unbacked("ListenStream=${MIOS_PORTS_X}", &produced).is_empty());
            let file = "EnvironmentFile=-/etc/mios/userenv.sh\n";
            for (unit, why) in [
                (format!("{file}ExecStart=/bin/x ${{MIOS_X}}"), ""),
                ("# ${MIOS_X}\nExecStart=/bin/x".into(), ""),
                ("ExecStart=/bin/x ${MIOS_X}".into(), "EnvironmentFile"),
                (
                    "EnvironmentFile=/etc/mios/other.env\nListenStream=${MIOS_X}".into(),
                    "EnvironmentFile",
                ),
                (
                    format!("{file}ExecStart=/bin/x ${{MIOS_NOPE:-1}}"),
                    "produce",
                ),
            ] {
                let unit = format!("[Service]\n{unit}\n");
                let ours = unbacked(&unit, &produced).join("\n");
                assert!(
                    ours.contains(why) && ours.is_empty() == why.is_empty(),
                    "{unit}: {ours}"
                );
                let root = tempfile::tempdir()?;
                write(
                    &root
                        .path()
                        .join("usr/share/mios/reference/env-baseline.txt"),
                    "MIOS_X=1\n",
                );
                write(&root.path().join(SYSTEM).join("t.service"), &unit);
                let check = run("bash")
                    .args(["automation/98-drift-checks.sh", "check_floated_env_backed"])
                    .env("MIOS_DRIFT_CHECK_ROOT", root.path());
                if why.is_empty() {
                    check.ok()?;
                } else {
                    check.refused(why)?;
                }
            }
            Ok(())
        },
    ),
    (
        "retired units leave no settings, pod membership or files",
        || {
            let units = files(&format!("^({SYSTEM}|{QUADLETS})/"));
            assert_eq!(leftovers(settings(), &units), [""; 0]);
            setting(&["containers", "mios-ide"]);
            let bad = "[containers.mios-code-server]\n[quadlets.enable]\nmios-code-server = false\n[pods.p]\nmembers = [\"mios-llm-heavy-alt\"]\n".parse()?;
            let unit = format!("{QUADLETS}/mios-llm-heavy-alt.container");
            let drop_in = format!("{SYSTEM}/mios-code-server.service.d/x.conf");
            assert_eq!(leftovers(&bad, &[&unit, &drop_in]).len(), 5);
            Ok(())
        },
    ),
    ("no snapshot of a rendered Quadlet waits for review", || {
        assert_eq!(files(r"\.snap\.new$"), [""; 0]);
        Ok(())
    }),
];
#[test]
fn cases() {
    table(CASES);
}
