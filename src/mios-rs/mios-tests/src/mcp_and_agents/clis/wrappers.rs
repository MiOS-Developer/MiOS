// AI-hint: Tests of the installed agent CLI wrappers, the pipeline agent runner and the war room: where the endpoint and model come from, and what each engine is given.
// AI-related: src/mios-rs/mios-tests/src/mcp_and_agents/clis.rs, install-mios-agents.sh, automation/cicd/05-run-agy-pipeline-agent.sh, usr/share/mios/agents/mios-a2o
use super::Get;
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const RUNNER: &str = "automation/cicd/05-run-agy-pipeline-agent.sh";
const WRAPPERS: [&str; 4] = [
    "mios-agent-agy",
    "mios-agent-claude",
    "mios-agent-gemini",
    "mios-llm",
];

/// The wrappers, installed under a folder of their own; `bin` in it is for stand-ins.
fn installed_wrappers() -> Get<(tempfile::TempDir, PathBuf)> {
    let dir = tempfile::tempdir()?;
    let run = run("bash")
        .args(["install-mios-agents.sh"])
        .env("DESTDIR", dir.path().join("root"));
    run.env("MIOS_AGREEMENT_BANNER", "off").ok()?;
    let bin = dir.path().join("root/usr/local/bin");
    Ok((dir, bin))
}

/// Notes the endpoint, model and arguments it was given beside itself, and answers like a gateway.
const RECORDER: &str = "#!/bin/sh\nprintf '%s\\0' \"$MIOS_AI_ENDPOINT\" \"$MIOS_AI_MODEL\" \"$@\" > \"$0.seen\"\n\
    printf '%s\\n' '{\"choices\":[{\"message\":{\"content\":\"mock-reply\"}}]}'\nexit ${STAND_IN_EXIT:-0}\n";

fn seen(bin: &Path, tool: &str) -> Option<Vec<String>> {
    let text = fs::read_to_string(bin.join(format!("{tool}.seen"))).ok()?;
    Some(text.split_terminator('\0').map(String::from).collect())
}

/// Judges what the tool was given: the endpoint, the model, then its arguments.
type Used<'a> = &'a dyn Fn(&[String], [&str; 2], &Done) -> Check;

/// Runs the program with every mix of install.env and exports, and hands on what its tool was given.
/// A key that comes from neither must be named, before the tool is run.
fn resolves(program: &Path, args: &[&str], tool: &str, check: Used) -> Check {
    const SSOT: [&str; 2] = ["http://ssot.invalid/v1", "ssot-model"];
    const CALLER: [&str; 2] = ["http://caller.invalid/v1", "caller-model"];
    const KEYS: [&str; 2] = ["MIOS_AI_ENDPOINT", "MIOS_AI_MODEL"];
    let dir = tempfile::tempdir()?;
    let bin = dir.path().join("bin");
    let line = |i: usize| format!("{}={}\n", KEYS[i], SSOT[i]);
    let (both, blank) = (line(0) + &line(1), format!("{}{}=\n", line(0), KEYS[1]));
    let (endpoint, model) = (line(0), line(1));
    for (file, given, want) in [
        (&*both, &[][..], Ok(SSOT)),
        (&both, &[0, 1], Ok(CALLER)),
        (&model, &[0], Ok([CALLER[0], SSOT[1]])),
        (&endpoint, &[1], Ok([SSOT[0], CALLER[1]])),
        (&endpoint, &[], Err(1)),
        (&blank, &[], Err(1)),
        ("", &[0], Err(1)),
        (&model, &[], Err(0)),
        ("", &[1], Err(0)),
        ("", &[], Err(0)),
    ] {
        let row = format!("{} install.env {file:?} given {given:?}", program.display());
        let etc = tempfile::tempdir()?;
        if !file.is_empty() {
            write(&etc.path().join("install.env"), file);
        }
        let tools = ["curl", "agy", "mios-agent-agy"];
        for name in tools {
            let _ = fs::remove_file(bin.join(format!("{name}.seen")));
            // The pipeline runner prefers the wrapper; the wrappers start the program itself.
            if name != "mios-agent-agy" || name == tool {
                stand_in(&bin, name, RECORDER);
            }
        }
        let mut run = run("bash")
            .args([program.to_str().unwrap()])
            .args(args)
            .path_first(&bin);
        run = run
            .env("MIOS_ETC_DIR", etc.path())
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
        for &key in given {
            run = run.env(KEYS[key], CALLER[key]);
        }
        let ran = || {
            tools
                .into_iter()
                .filter(|name| seen(&bin, name).is_some())
                .collect::<Vec<_>>()
        };
        match want {
            Ok(want) => {
                let done = run.done()?;
                assert_eq!(done.code, 0, "{row}: {}", done.err);
                assert_eq!(ran(), [tool], "{row}");
                check(&seen(&bin, tool).unwrap(), want, &done)
                    .map_err(|e| format!("{row}: {e}"))?;
            }
            Err(missing) => {
                let said = run.refused(&format!("{} is unset", KEYS[missing]));
                lacks(
                    &said.map_err(|e| format!("{row}: {e}"))?,
                    &[&format!("{} is unset", KEYS[1 - missing])],
                )?;
                assert!(ran().is_empty(), "{row}");
            }
        }
    }
    Ok(())
}

/// Every endpoint or model variable, under any name, that gets a literal value or default.
fn literal_defaults(text: &str) -> Vec<&str> {
    let name = r"\w*(?:endpoint|model)\w*";
    let find = |pattern: String| Regex::new(&pattern).unwrap();
    // `$NAME` and `$(...)` are lookups; `$'...'` and `$"..."` are literals.
    let looks_up = |rest: &str| {
        let rest = rest.strip_prefix(['"', '\'']).unwrap_or(rest);
        rest.strip_prefix('$')
            .is_some_and(|rest| !rest.starts_with(['"', '\'']))
    };
    let defaults = find(format!(r"(?i)\$\{{{name}:?[-=]"));
    let defaults = defaults.find_iter(text).filter(|found| {
        let rest = &text[found.end()..];
        !looks_up(rest) && !rest.trim_start_matches(['"', '\'']).starts_with('}')
    });
    let set = find(format!(r"(?i){name}\+?="));
    let set = set.find_iter(text).filter(|found| {
        let rest = &text[found.end()..];
        let ends = |c: char| c.is_whitespace() || ";&|)".contains(c);
        let value = rest.trim_start_matches(['"', '\'']);
        !text[..found.start()].ends_with('$')
            && !rest.starts_with('=')
            && !looks_up(rest)
            && !value.is_empty()
            && !value.starts_with(ends)
    });
    defaults.chain(set).map(|found| found.as_str()).collect()
}

const CASES: &[Case] = &[
    (
        "the installer puts four working wrappers and the canonical prompt in place",
        || {
            let (dir, bin) = installed_wrappers()?;
            let root = dir.path().join("root");
            assert_eq!(
                fs::read_to_string(root.join("usr/share/mios/ai/system.md"))?,
                text("usr/share/mios/ai/system.md")
            );
            assert!(!root.join("etc").exists(), "/etc is the operator's");
            let mut found: Vec<_> = fs::read_dir(&bin)?
                .map(|file| file.unwrap().file_name().into_string().unwrap())
                .collect();
            found.sort();
            assert_eq!(found, WRAPPERS);
            for name in WRAPPERS {
                assert!(
                    fs::read_to_string(bin.join(name))?.starts_with("#!/usr/bin/env bash\n"),
                    "{name}"
                );
                run("bash").args(["-n"]).args([bin.join(name)]).ok()?;
                run("test").args(["-x"]).args([bin.join(name)]).ok()?;
            }
            Ok(())
        },
    ),
    (
        "the wrappers resolve the endpoint and the model each on its own",
        || {
            if !installed("jq") {
                return skip("jq");
            }
            let (_dir, bin) = installed_wrappers()?;
            resolves(
                &bin.join("mios-agent-agy"),
                &["-p", "task"],
                "agy",
                &|seen, want, _| {
                    assert_eq!(seen, [want[0], want[1], "-p", "task"]);
                    Ok(())
                },
            )?;
            resolves(
                &bin.join("mios-llm"),
                &["which", "law?"],
                "curl",
                &|seen, [endpoint, model], done| {
                    assert_eq!(done.out, "mock-reply\n");
                    let url = format!("{endpoint}/chat/completions");
                    assert_eq!(
                        seen[2..7],
                        ["-sS", &url, "-H", "Content-Type: application/json", "-d"]
                    );
                    assert_eq!(seen.len(), 8);
                    let prompt = done.err.trim().rsplit("prompt: ").next().unwrap();
                    let system = fs::read_to_string(repo().join(prompt))?;
                    // Nothing but this: no temperature or other sampling value.
                    let body = json!({"model": model, "stream": false, "messages": [
                {"role": "system", "content": system.trim_end_matches('\n')}, {"role": "user", "content": "which law?"}]});
                    assert_eq!(serde_json::from_str::<Value>(&seen[7])?, body);
                    Ok(())
                },
            )
        },
    ),
    (
        "the pipeline agent runner resolves both and passes a failure on",
        || {
            let dir = tree(&[RUNNER]);
            let runner = dir.path().join(RUNNER);
            resolves(&runner, &["task"], "mios-agent-agy", &|seen, want, _| {
                assert_eq!(
                    seen,
                    [want[0], want[1], "-p", "task", "--output-format", "json"]
                );
                Ok(())
            })?;
            // A planted default would hide behind the endpoint that does resolve.
            let entry = "run_pipeline_agent() {\n";
            assert_eq!(text(RUNNER).matches(entry).count(), 1);
            let planted = text(RUNNER).replace(
                entry,
                &format!("{entry}MIOS_AI_MODEL=\"${{MIOS_AI_MODEL:-literal-model}}\"\n"),
            );
            assert!(!literal_defaults(&planted).is_empty());
            let copy = dir.path().join("planted/automation/cicd/runner.sh");
            write(&copy, &planted);
            let caught = resolves(&copy, &["task"], "mios-agent-agy", &|_, _, _| Ok(()));
            has(
                &caught.unwrap_err().to_string(),
                &["was accepted, expected: MIOS_AI_MODEL is unset"],
            )?;

            let bin = dir.path().join("bin");
            stand_in(&bin, "agy", RECORDER);
            for code in ["0", "1"] {
                let run = run("bash")
                    .args([&runner])
                    .path_first(&bin)
                    .env("STAND_IN_EXIT", code)
                    .dir(dir.path());
                let run = run
                    .env("MIOS_ETC_DIR", dir.path())
                    .env("MIOS_AI_ENDPOINT", "http://caller.invalid/v1");
                let done = run.env("MIOS_AI_MODEL", "caller-model").done()?;
                assert!(seen(&bin, "agy").is_some(), "{}", done.err);
                assert_eq!(
                    (done.code == 0, done.out.contains("Completed Successfully")),
                    (code == "0", code == "0"),
                    "{}",
                    done.err
                );
                fs::remove_file(bin.join("agy.seen"))?;
            }
            lacks(text(RUNNER), &["--dangerously-skip-permissions", "|| true"])
        },
    ),
    ("the daily pipeline steps run", || {
        for (step, says) in [
            ("01-ingest-daily-telemetry.sh", "[01-INGEST]"),
            ("02-distill-agent-weights.py", "[02-DISTILL]"),
            ("03-build-bootc-oci.sh", "[03-BUILD]"),
            ("04-deploy-atomic-switch.sh", "[04-DEPLOY]"),
        ] {
            has(
                &run(repo().join("automation/cicd").join(step)).ok()?,
                &[says],
            )?;
        }
        run("test").args(["-x", RUNNER]).ok()?;
        Ok(())
    }),
    ("no endpoint or model has a literal default", || {
        for planted in [
            r#"MODEL="${MODEL:-literal-model}""#,
            r#"ENDPOINT="${MIOS_AI_ENDPOINT-http://literal.invalid/v1}""#,
            r#": "${MIOS_AI_MODEL:=literal-model}""#,
            ": ${ENDPOINT=http://literal.invalid/v1}",
            r#"MODEL="${MODEL:-"literal-model"}""#,
            "[[ -n $MODEL ]] || MODEL=literal-model",
            "export MIOS_AI_ENDPOINT='http://literal.invalid/v1'",
            r#"local model="literal-model""#,
            "agy --model=literal-model",
            "export MIOS_AI_ENDPOINT=$'http://literal.invalid/v1'",
            r#"MODEL="${MODEL:-$'literal-model'}""#,
            r#"MODEL=$"literal-model""#,
            "MIOS_AI_MODEL+=literal-model",
        ] {
            assert!(!literal_defaults(planted).is_empty(), "missed: {planted}");
        }
        for fine in [
            r#"ENDPOINT="${MIOS_AI_ENDPOINT:-$(_mios_env MIOS_AI_ENDPOINT)}""#,
            r#"export MIOS_AI_MODEL="${MIOS_AI_MODEL:-$(_mios_env MIOS_AI_MODEL)}""#,
            r#"MODEL="${MIOS_AI_MODEL:-${resolved_model}}""#,
            r#": "${MODEL:?MIOS_AI_MODEL is unset -- install.env is missing or stale}""#,
            r#"jq -n --arg model "$MODEL" '{model:$model}'"#,
            r#"local f="${MIOS_ETC_DIR:-/etc/mios}/install.env""#,
            r#"sed -n "s/^$1=//p" "$f""#,
            r#"[[ $MODEL == "$want" ]]"#,
            "MODEL=",
            r#"MODEL=""; ENDPOINT=$(_mios_env MIOS_AI_ENDPOINT)"#,
            "MODEL+=$suffix",
        ] {
            assert_eq!(literal_defaults(fine), [""; 0], "{fine}");
        }
        let (_dir, bin) = installed_wrappers()?;
        let wrappers = WRAPPERS.map(|name| (name, fs::read_to_string(bin.join(name)).unwrap()));
        let ours = ["install-mios-agents.sh", RUNNER].map(|name| (name, text(name).to_string()));
        for (name, script) in wrappers.into_iter().chain(ours) {
            assert_eq!(literal_defaults(&script), [""; 0], "{name}");
        }
        Ok(())
    }),
    (
        "the war room hands each engine its prompt and falls back when a quota runs out",
        || {
            let prompt = "say \"$HOME\" & it's `done`";
            for (engine, answers, fallback, exit, status, want) in [
                (
                    "agy",
                    true,
                    "claude",
                    "0",
                    "0",
                    vec!["agy got", "-p", prompt],
                ),
                (
                    "claude",
                    true,
                    "claude",
                    "0",
                    "0",
                    vec!["claude got", prompt],
                ),
                (
                    "gemini",
                    true,
                    "claude",
                    "0",
                    "0",
                    vec!["gemini got", prompt],
                ),
                (
                    "agy",
                    false,
                    "claude",
                    "0",
                    "0",
                    vec![
                        "retrying on fallback engine 'claude'",
                        "claude got",
                        prompt,
                        "completed task successfully",
                    ],
                ),
                (
                    "agy",
                    false,
                    "claude",
                    "3",
                    "3",
                    vec!["claude got", "fallback engine 'claude' failed rc=3"],
                ),
                (
                    "agy",
                    false,
                    "none",
                    "0",
                    "1",
                    vec!["agy: quota exhausted (429)"],
                ),
            ] {
                let home = tempfile::tempdir()?;
                let bin = home.path().join(".local/bin");
                let got = "#!/bin/sh\necho \"${0##*/} got $*\"\nexit $STAND_IN_EXIT\n";
                // Out of quota it says nothing, exits 0 and only its own log tells.
                let dry = "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" != --log-file ] || echo 'RESOURCE_EXHAUSTED: quota limit reached' > \"$2\"; shift; done\n";
                stand_in(&bin, "agy", if answers { got } else { dry });
                stand_in(&bin, "claude", got);
                stand_in(&bin, "gemini", got);
                // A window runs its command, the last argument, at once.
                stand_in(&bin, "tmux", "#!/bin/sh\n[ \"$1\" = new-window ] || exit 0\nfor last; do :; done\neval \"$last\"\n");
                let run = run("bash")
                    .args(["usr/share/mios/agents/mios-a2o", "dispatch", "job", engine])
                    .input(prompt);
                let run = run.env("HOME", home.path()).env("STAND_IN_EXIT", exit);
                run.env("MIOS_FRONTIER_LANE_B_FALLBACK_ENGINE", fallback)
                    .ok()?;
                let read =
                    |name: &str| fs::read_to_string(home.path().join(".mios-a2o").join(name));
                let log = read("logs/job.log")?;
                has(&log, &want)?;
                assert_eq!(read("status/job.status")?.trim(), status, "{log}");
                assert_eq!(
                    log.contains("retrying"),
                    !answers && fallback == "claude",
                    "{log}"
                );
            }
            Ok(())
        },
    ),
];

#[test]
fn wrappers() {
    table(CASES);
}
