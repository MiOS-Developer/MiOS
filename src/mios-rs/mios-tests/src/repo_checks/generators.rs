// AI-hint: Tests of the generators: check mode against write mode, the sync plan, the projection registry, and the gate's build-cruft and unit-condition checks.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs, tools/native/mios-gen/src/main.rs, automation/98-drift-checks.sh
use crate::support::*;
use std::{collections::HashMap, fs, path::Path};

const GATE: &str = "automation/98-drift-checks.sh";

fn gate(root: &Path, check: &str) -> Run {
    run("bash")
        .args([GATE, check])
        .env("MIOS_DRIFT_CHECK_ROOT", root)
}

/// Each generator the gate shows evidence for, with the files it writes, from the gate's own text.
fn projections(gate: &str) -> Result<Vec<(String, Vec<String>)>, String> {
    let find = |pattern: &str| regex::Regex::new(pattern).unwrap();
    let start = find(r"^check_[a-z0-9_]+\(\)\s*\{");
    let call = find(r#""\$(?:bin|gen)"\s+([a-z][a-z-]+)\s+--root"#);
    let quoted = find(r#""([^"]+)""#);
    let (mut called, mut found) = (None, Vec::new());
    for line in gate.lines() {
        if start.is_match(line) {
            called = None;
        }
        if let Some(verb) = call.captures(line) {
            called = Some(verb[1].to_owned());
        }
        if !line.contains("_emit_projection_evidence ") {
            continue;
        }
        let mut args: Vec<String> = quoted.captures_iter(line).map(|c| c[1].into()).collect();
        if args.len() < 2 {
            continue;
        }
        let verb = args.remove(0);
        if called.as_ref() != Some(&verb) {
            return Err(format!("no call of {verb} before its evidence"));
        }
        found.push((verb, args));
    }
    Ok(found)
}

/// What the sync plan lacks for renderers the gate checks.
fn plan_gaps(steps: &[toml::Value]) -> Vec<String> {
    let at = |id: &str| steps.iter().position(|s| s["id"].as_str() == Some(id));
    let mut gaps = Vec::new();
    for (verb, output) in [
        ("render-chrony", "etc/chrony.conf"),
        ("render-nut", "etc/ups"),
    ] {
        let args = |step: &toml::Value| {
            let calls = step.get("calls")?.as_array()?;
            let args = calls.iter().filter_map(|call| call.get("args")?.as_array());
            args.into_iter()
                .find(|args| args[0].as_str() == Some(verb))
                .cloned()
        };
        match steps
            .iter()
            .enumerate()
            .find_map(|(i, step)| Some((i, args(step)?)))
        {
            None => gaps.push(format!("{verb} is missing")),
            Some((i, args)) => {
                if !args.contains(&format!("{{root}}/{output}").into()) {
                    gaps.push(format!("{verb} does not write {output}"));
                }
                // indexes.projection digests what the renderers write.
                if Some(i) > at("indexes.projection") {
                    gaps.push(format!("{verb} is late"));
                }
            }
        }
    }
    gaps
}

pub const CASES: &[Case] = &[
    ("check mode refuses what write mode would change", || {
        let pairs = projections(text(GATE))?;
        assert!(!pairs.is_empty(), "the gate names no projection");
        let orphan = "check_bad() {\n_emit_projection_evidence \"gate-index\" \"out\"\n}";
        assert!(projections(orphan)
            .unwrap_err()
            .contains("no call of gate-index"));

        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let copy = "git ls-files -z | tar --null -T - -cf - | tar -xf - -C \"$0\" && cd \"$0\" && git init -q && git add .";
        run("bash")
            .args(["-o", "pipefail", "-c", copy])
            .args([root])
            .limit(300)
            .ok()?;
        let size = regex::Regex::new(r#"minsize\s*=\s*"[^"]+""#)?;
        for (verb, targets) in &pairs {
            let generate = |mode: &[&str]| {
                let run = native("mios-gen")
                    .args([verb.as_str(), "--root"])
                    .args([root])
                    .args(mode);
                run.env("MIOS_DRIFT_ROOT", root).limit(300).done()
            };
            // The gate index is not tracked, so it may be missing until the first write.
            let read = || -> Vec<Option<Vec<u8>>> {
                let read = |target| fs::read(root.join(target)).ok();
                targets.iter().map(read).collect()
            };
            let committed = read();
            let first = generate(&["--check"])?;
            assert!(read() == committed, "{verb} --check wrote");
            let wrote = generate(&[])?;
            assert_eq!(wrote.code, 0, "{verb}: {}", wrote.err);
            let written = read();
            assert!(!written.contains(&None), "{verb} did not write {targets:?}");
            assert!(
                written == committed || first.code != 0,
                "{verb} --check passed a stale tree"
            );
            for (target, bytes) in targets
                .iter()
                .zip(&written)
                .chain(targets.iter().zip(&committed))
            {
                let crlf = bytes.as_ref().is_some_and(|bytes| bytes.contains(&b'\r'));
                assert!(!crlf, "{target} has a carriage return");
            }
            let clean = generate(&["--check"])?;
            assert_eq!(clean.code, 0, "{verb}: {}", clean.err);

            let target = root.join(&targets[0]);
            let body = fs::read_to_string(&target)?;
            // bib-configs owns only minsize and keeps the rest of the file.
            let planted = if verb == "bib-configs" {
                size.replace(&body, r#"minsize = "1 GiB""#).into_owned()
            } else {
                format!("{body}\n# planted projection drift\n")
            };
            assert_ne!(planted, body, "{verb}: nothing planted");
            fs::write(&target, planted)?;
            assert_ne!(
                generate(&["--check"])?.code,
                0,
                "{verb} --check passed planted drift"
            );
            assert_eq!(generate(&[])?.code, 0);
            assert_eq!(
                generate(&["--check"])?.code,
                0,
                "{verb} did not repair the drift"
            );
        }

        let index = fs::read_to_string(root.join("usr/share/mios/reference/drift-gate-index.tsv"))?;
        let rows: Vec<Vec<&str>> = index
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.split('\t').collect())
            .collect();
        assert!(rows.len() > 100, "the index lists {} checks", rows.len());
        let mut described = HashMap::new();
        for row in &rows {
            assert_eq!(row.len(), 3, "{row:?}");
            if let Some(other) = described.insert(row[2], row[1]) {
                return Err(
                    format!("{other} and {} share the description {}", row[1], row[2]).into(),
                );
            }
        }
        Ok(())
    }),
    (
        "the sync plan refreshes chrony and NUT before the indexes",
        || {
            let steps = setting(&["generation", "sync", "steps"])
                .as_array()
                .unwrap();
            assert_eq!(plan_gaps(steps), [""; 0]);
            for output in ["etc/chrony.conf", "etc/ups"] {
                assert!(repo().join(output).exists(), "{output}");
            }
            let nut = steps
                .iter()
                .position(|s| s["id"].as_str() == Some("nut.projection"))
                .unwrap();
            let mut missing = steps.clone();
            let late = missing.remove(nut);
            assert_eq!(plan_gaps(&missing), ["render-nut is missing"]);
            missing.push(late);
            assert_eq!(plan_gaps(&missing), ["render-nut is late"]);
            let other = toml::to_string(setting(&["generation", "sync"]))?
                .replace("etc/chrony.conf", "etc/other");
            let other: toml::Table = other.parse()?;
            assert_eq!(
                plan_gaps(other["steps"].as_array().unwrap()),
                ["render-chrony does not write etc/chrony.conf"]
            );
            Ok(())
        },
    ),
    (
        "a sync step comes after the steps whose files it reads",
        || {
            let steps = setting(&["generation", "sync", "steps"]);
            let ids = steps.as_array().unwrap().iter();
            let ids: Vec<_> = ids.map(|step| step["id"].as_str().unwrap()).collect();
            let at = |id: &str| ids.iter().position(|i| *i == id).expect(id);
            for (writes, reads) in [
                ("keybindings.projection", "dotfiles.projection"),
                ("deployment.projection", "indexes.projection"),
                ("deployment.projection", "names.registry"),
                ("security.policy", "names.registry"),
                ("toolchain.pin", "names.registry"),
                ("deployment.projection", "manual.sections"),
                ("manual.sections", "manpages.projection"),
                ("manual.sections", "ai.metadata"),
                ("corpus.ledger", "ai.metadata"),
                ("names.registry", "ai.metadata"),
            ] {
                assert!(at(writes) < at(reads), "{reads} runs before {writes}");
            }
            Ok(())
        },
    ),
    (
        "the sync plan renders what check_edge_generators compares, and both phone apps",
        || {
            let missing = |steps: &str| -> Vec<String> {
                let rows = setting(&["laws", "projection_registry", "surfaces"]);
                let rows = rows.as_array().unwrap().iter();
                let edge =
                    rows.filter(|row| row["check"].as_str() == Some("check_edge_generators"));
                let names = edge.map(|row| row["generator"].as_str().unwrap());
                let scripts = names.filter(|name| name.ends_with(".py"));
                let names = scripts.map(|name| name.rsplit('/').next().unwrap().to_owned());
                let others = [
                    "mios-portal-edge",
                    "render-ios-portal-themes.py",
                    "render-android-portal-themes.py",
                ];
                let names = names.chain(others.map(String::from));
                names.filter(|name| !steps.contains(name)).collect()
            };
            let steps = setting(&["generation", "sync", "steps"]).to_string();
            assert_eq!(missing(&steps), [""; 0]);
            let less = steps.replace("gpu_terminal.py", "x");
            assert_eq!(missing(&less), ["gpu_terminal.py"]);
            Ok(())
        },
    ),
    (
        "the settings name both template checks and the unit generator",
        || {
            let laws = setting(&["laws", "laws"]).as_array().unwrap();
            let law = laws
                .iter()
                .find(|law| law["id"].as_integer() == Some(16))
                .unwrap();
            let (_, named) = law["enforced_by"]
                .as_str()
                .unwrap()
                .split_once(':')
                .unwrap();
            let named: Vec<&str> = named.split(',').collect();
            for check in ["check_template_conformance", "check_templates_compilation"] {
                assert!(named.contains(&check), "law 16 does not name {check}");
            }
            let exempt = setting(&["testing", "negative_coverage_exempt", "exempt"])
                .as_array()
                .unwrap();
            assert!(!exempt.contains(&"check_templates_compilation".into()));

            let surfaces = setting(&["laws", "projection_registry", "surfaces"])
                .as_array()
                .unwrap();
            let units: Vec<_> = surfaces
                .iter()
                .filter(|s| s["check"].as_str() == Some("check_unit_projection"))
                .collect();
            assert_eq!(units.len(), 1);
            assert_eq!(
                units[0]["generator"].as_str(),
                Some("tools/native/mios-unit-gen/src/lib.rs")
            );
            has(
                units[0]["output"].as_str().unwrap(),
                &["--check", "--selftest", "[units.*]"],
            )?;
            assert_eq!(
                setting(&["migration", "use_rust_value_dup"]).as_bool(),
                Some(true)
            );
            Ok(())
        },
    ),
    (
        "tracked build cruft under usr/libexec/mios is refused",
        || {
            const CRUFT: [&str; 3] = [
                "usr/libexec/mios/gen.bak",
                "usr/libexec/mios/57-x.sh.retrytest",
                "usr/libexec/mios/__pycache__/a.cpython-312.pyc",
            ];
            let dir = tempfile::tempdir()?;
            let track = |paths: &[&str]| {
                for path in paths {
                    write(&dir.path().join(path), "x\n");
                }
                run("sh")
                    .args(["-c", "git init -q && git add -A"])
                    .dir(dir.path())
                    .ok()
            };
            track(&["usr/libexec/mios/mios-tool", "usr/share/x.bak"])?;
            gate(dir.path(), "check_libexec_build_cruft").ok()?;
            track(&CRUFT)?;
            let refused =
                gate(dir.path(), "check_libexec_build_cruft").refused("tracked build cruft")?;
            has(&refused, &CRUFT)?;
            lacks(&refused, &["mios-tool", "usr/share/x.bak"])?;
            assert_eq!(
                files(r"^usr/libexec/mios/.*(\.bak$|\.retrytest|__pycache__)"),
                [""; 0]
            );
            Ok(())
        },
    ),
    ("generated units keep every condition and assertion", || {
        const UNIT: &str = "[Unit]\nConditionVirtualization=wsl\nConditionPathExists=!/etc/no\nConditionPathExistsGlob=/dev/dri/*\n[Service]\nExecStart=/bin/true\n";
        let compared = |generated: &str| {
            let dir = tempfile::tempdir().unwrap();
            for (side, unit) in [("shipped", UNIT), ("generated", generated)] {
                for name in ["a.service", "sub.service.d/10.conf"] {
                    write(&dir.path().join(side).join(name), unit);
                }
            }
            gate(repo(), "check_condition_fidelity")
                .env("MIOS_COND_GOLDEN_DIR", dir.path().join("shipped"))
                .env("MIOS_COND_GEN_DIR", dir.path().join("generated"))
                .done()
        };
        let same = compared(UNIT)?;
        assert_eq!(same.code, 0, "{same:?}");
        has(&same.out, &["2 units checked"])?;
        for (from, to, why) in [
            (
                "ConditionVirtualization=wsl\n",
                "",
                "drops ConditionVirtualization=wsl",
            ),
            (
                "=!/etc/no",
                "=/etc/no",
                "drops ConditionPathExists=!/etc/no",
            ),
            (
                "ExistsGlob",
                "Exists",
                "drops ConditionPathExistsGlob=/dev/dri/*",
            ),
            (
                "[Service]",
                "AssertPathExists=/x\n[Service]",
                "adds AssertPathExists=/x",
            ),
        ] {
            let broken = compared(&UNIT.replace(from, to))?;
            assert_ne!(broken.code, 0, "accepted: {why}");
            has(&(broken.out + &broken.err), &[why])?;
        }
        for (unit, host) in [
            ("mios-wsl-early", "wsl"),
            ("mios-hyperv-enhanced", "microsoft"),
        ] {
            let unit = text(&format!("usr/lib/systemd/system/{unit}.service"));
            assert!(unit_values(unit, "Unit", "ConditionVirtualization").contains(&host));
        }
        Ok(())
    }),
];
