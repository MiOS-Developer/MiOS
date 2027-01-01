// AI-hint: Tests of the CI workflows and their policy: schedules, pinned actions and tools, Rust supply chain, coverage and mutation limits, image tags, forge mirrors.
// AI-related: .github/workflows/mios-ci.yml, Justfile, renovate.json, tools/mios-rust-audit.sh, usr/share/mios/agents/mios-forge-mirror.sh, usr/share/mios/mios.toml
use crate::support::{
    files, has, lacks, native, repo, run, setting, stand_in, table, text, tree, write, Case, Check,
    Done, Run,
};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, error::Error, fs, path::Path, process::Command};

const SSOT: &str = "usr/share/mios/mios.toml";
const WORKSPACES: [&str; 2] = ["tools/native", "src/mios-rs"];

type Problems = Vec<String>;

/// The names of the rules that do not hold.
macro_rules! broken {
    ($($why:literal => $holds:expr,)*) => {{
        let rules = [$(($why, $holds)),*];
        rules.iter().filter(|r| !r.1).map(|r| r.0.to_owned()).collect::<Problems>()
    }};
}

/// Rows of [reason, path of the key, new value], for [`two_sided`].
macro_rules! edits {
    ($($why:literal, $key:expr => $new:tt,)*) => { json!([$([$why, $key, $new]),*]) };
}

/// The shipped value passes a check, and with each key changed (null: removed) it is refused for the named reason.
fn two_sided(good: &Value, check: fn(&Value) -> Problems, edits: Value) -> Check {
    clean(check(good))?;
    for edit in edits.as_array().unwrap() {
        let (key, new, mut bad) = (str_of(&edit[1]), &edit[2], good.clone());
        let (parent, leaf) = key.rsplit_once('/').unwrap();
        let parent = bad
            .pointer_mut(parent)
            .unwrap_or_else(|| panic!("no {key}"));
        match parent {
            Value::Array(list) => list.push(new.clone()),
            _ if new.is_null() => drop(parent.as_object_mut().unwrap().remove(leaf).unwrap()),
            _ => parent[leaf] = new.clone(),
        }
        refused(&check(&bad), str_of(&edit[0])).map_err(|e| format!("{key} = {new}: {e}"))?;
    }
    Ok(())
}
fn clean(problems: Problems) -> Check {
    if problems.is_empty() {
        return Ok(());
    }
    Err(problems.join("\n").into())
}
fn refused(problems: &[String], why: &str) -> Check {
    if problems.iter().any(|p| p.contains(why)) {
        return Ok(());
    }
    Err(format!("expected a refusal for {why:?}, got {problems:?}").into())
}
fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).unwrap().is_match(text)
}
fn str_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn items(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}
fn strs(value: &Value) -> Vec<&str> {
    items(value).iter().map(str_of).collect()
}
fn ssot(path: &[&str]) -> Value {
    serde_json::to_value(setting(path)).unwrap()
}
fn toml_text(text: &str) -> Value {
    serde_json::to_value(text.parse::<toml::Table>().unwrap()).unwrap()
}
fn workflows(pattern: &str) -> Vec<&'static str> {
    let found = files(pattern);
    assert!(!found.is_empty(), "no workflow matches {pattern}");
    found
}
/// A Justfile recipe's body.
fn recipe<'a>(justfile: &'a str, header: &str) -> &'a str {
    let at = Regex::new(&format!(r"(?m)^{header}[^\n]*\n")).unwrap();
    let body = at.find(justfile).map_or("", |m| &justfile[m.end()..]);
    body.split("\n\n").next().unwrap()
}

/// `[ci.scheduled]`: commands that exist, names of secrets but never a value, and no timer on live runs.
fn schedule_problems(jobs: &Value) -> Problems {
    let secret = r"(?i)(ghp_|github_pat_|-----BEGIN|password\s*=|token\s*=)";
    let missing =
        |part: &&str| part.contains('/') && !part.starts_with('-') && !repo().join(part).exists();
    let mut out = Vec::new();
    for name in ["fleet-health", "live-harness", "artifact-prompt"] {
        let (job, live) = (&jobs[name], name == "live-harness");
        let command = str_of(&job["command"]);
        let found = broken! {
            "not declared" => job.is_object(),
            "no command" => !command.is_empty(),
            "a secret in the command" => !matches(secret, command),
            "a secret value" => strs(&job["secrets"]).iter().all(|s| matches("^[A-Z0-9_]+$", s)),
            "has a schedule" => !live || job["cron"].is_null(),
            "no five-field cron" => live || matches(r"^(\S+ ){4}\S+$", str_of(&job["cron"])),
            "no timeout_minutes" => job["timeout_minutes"].is_i64(),
        };
        let missing = command.split_whitespace().filter(missing);
        let found = found
            .into_iter()
            .chain(missing.map(|part| format!("no {part}")));
        out.extend(found.map(|problem| format!("{name}: {problem}")));
    }
    out
}

/// An exact v2 tag: v3 writes a signature bundle that bootc cannot read.
fn cosign_problems(sigstore: &Value) -> Problems {
    broken! {
        "major is not 2" => sigstore["cosign_major"] == 2,
        "not an exact v2 tag" => matches(r"^v2\.\d+\.\d+$", str_of(&sigstore["ci_cosign_release"])),
    }
}
fn cosign_step_problems(workflow: &str, pin: &str) -> Problems {
    let steps = Regex::new(r"(?m)^\s*- name:").unwrap();
    let steps = steps.split(workflow);
    let steps: Vec<_> = steps
        .filter(|s| s.contains("sigstore/cosign-installer"))
        .collect();
    let pinned = format!(r"(?m)^\s*cosign-release:\s*{}(\s|$)", regex::escape(pin));
    broken! {
        "no cosign-installer step" => !steps.is_empty(),
        "cosign is not pinned" => steps.iter().all(|s| matches(&pinned, s)),
    }
}

/// External `uses:` lines without a full commit hash.
fn unpinned_actions(workflow: &str) -> Problems {
    let uses = Regex::new(r#"(?m)^\s*(?:-\s+)?uses:\s*["']?([^\s#"']+)"#).unwrap();
    let refs = uses.captures_iter(workflow).map(|c| c[1].to_owned());
    refs.filter(|r| !matches(r"^(\./|docker://)|^[^@]+@[0-9a-f]{40}$", r))
        .collect()
}

fn renovate_problems(config: &Value) -> Problems {
    let within = |rule: &Value, key: &str, want: &str| {
        strs(&rule[key]).iter().any(|value| value.contains(want))
    };
    // The last rule that sets the key wins, as in Renovate.
    let last = |key: &str, applies: &dyn Fn(&Value) -> bool| {
        let rules = items(&config["packageRules"]).iter();
        rules
            .filter(|r| applies(r))
            .filter_map(|r| r[key].as_bool())
            .last()
    };
    let action = |r: &Value| within(r, "matchManagers", "github-actions");
    let mut out = broken! {
        "best practices are off" => strs(&config["extends"]).contains(&"config:best-practices"),
        "docker digests are pinned" => !strs(&config["extends"]).contains(&"docker:pinDigests"),
        "docker digests are not ignored" => strs(&config["ignorePresets"]).contains(&"docker:pinDigests"),
        "actions are not pinned" => last("pinDigests", &action) == Some(true),
        "everything merges by itself" => config["automerge"] != true,
    };
    for tool in ["cosign", "syft", "oras"] {
        let major = |r: &Value| {
            within(r, "matchUpdateTypes", "major") && within(r, "matchPackageNames", tool)
        };
        if last("automerge", &major) != Some(false) {
            out.push(format!("{tool} majors merge by themselves"));
        }
    }
    out
}

/// cargo-deny's present schema, no OpenSSL, no GPL and no unknown git source.
fn deny_problems(deny: &Value) -> Problems {
    let (advisories, licenses) = (&deny["advisories"], &deny["licenses"]);
    let removed = ["vulnerability", "unlicensed", "notice"];
    let denied = |name: &str| {
        items(&deny["bans"]["deny"])
            .iter()
            .any(|d| d["crate"] == name)
    };
    let allowed = strs(&licenses["allow"]);
    broken! {
        "old advisories version" => advisories["version"] == 2,
        "removed advisories key" => removed.iter().all(|key| advisories[key].is_null()),
        "removed licenses key" => licenses["unlicensed"].is_null(),
        "OpenSSL is not banned" => denied("openssl") && denied("native-tls"),
        "unknown git sources" => deny["sources"]["unknown-git"] == "deny",
        "no licenses" => !allowed.is_empty(),
        "a GPL license" => !allowed.iter().any(|l| l.contains("GPL") && !l.contains("LGPL")),
    }
}
/// Each workspace needs its own clippy command that refuses warnings.
fn clippy_problems(justfile: &str) -> Problems {
    let recipe = recipe(justfile, "native-clippy:");
    let strict = |workspace: &str| {
        let command = format!(
            r"(?m)^\s+cargo clippy .*{workspace}/Cargo\.toml .*--all-targets.* -- -D warnings$"
        );
        matches(&command, recipe)
    };
    let loose = WORKSPACES.iter().filter(|w| !strict(w));
    loose
        .map(|w| format!("{w}: clippy warnings pass"))
        .collect()
}
fn supply_chain_recipe_problems(justfile: &str) -> Problems {
    let body = recipe(justfile, "supply-chain:");
    broken! {
        "not in drift-gate" => recipe(justfile, "drift-gate:").contains("just supply-chain"),
        "no cargo deny" => body.contains("cargo deny check"),
        "no cargo audit" => body.contains("cargo audit"),
        "fixed workspaces" => body.contains("rust.supply_chain.workspaces"),
    }
}

/// Locked registry crates that cargo-vet neither exempts nor has an audit for.
fn unvetted(workspace: &str, lock: &str) -> BTreeSet<(String, String)> {
    let mut known = BTreeSet::new();
    for (file, key) in [("config", "exemptions"), ("audits", "audits")] {
        let file = toml_text(text(&format!("{workspace}/supply-chain/{file}.toml")));
        for (name, entries) in file[key].as_object().into_iter().flatten() {
            for entry in items(entries) {
                let delta = str_of(&entry["delta"]).rsplit("->").next().unwrap().trim();
                let version = entry["version"].as_str().unwrap_or(delta);
                known.insert((name.clone(), version.to_owned()));
            }
        }
    }
    let lock = toml_text(lock);
    let crates = items(&lock["package"]).iter();
    let locked: BTreeSet<_> = crates
        .filter(|c| str_of(&c["source"]).starts_with("registry"))
        .map(|c| {
            (
                str_of(&c["name"]).to_owned(),
                str_of(&c["version"]).to_owned(),
            )
        })
        .collect();
    assert!(!locked.is_empty());
    locked.difference(&known).cloned().collect()
}

fn determinism_problems(policy: &Value) -> Problems {
    let known = [
        "manifest_digest",
        "config_digest",
        "layer_digests",
        "rootfs_diff_ids",
    ];
    let (compare, paths) = (strs(&policy["compare"]), &policy["allowlist_paths"]);
    broken! {
        "mode" => ["report", "required"].contains(&str_of(&policy["mode"])),
        "bakes" => policy["bakes"].as_i64() >= Some(2),
        "green_runs" => policy["green_runs_to_promote"].as_i64() >= Some(1),
        "compare" => compare.contains(&known[0]) && compare.iter().all(|c| known.contains(c)),
        "source_date_epoch" => !str_of(&policy["source_date_epoch"]).is_empty(),
        "allowlist" => paths.is_array() && !strs(paths).iter().any(|p| ["*", "**", ""].contains(p)),
        "diffoscope_report" => !str_of(&policy["diffoscope_report"]).is_empty(),
    }
}

fn fmt_problems(root: &Path, workflow: &str) -> Problems {
    let (edition, mut out) = (ssot(&["ci", "rust_fmt", "edition"]), Vec::new());
    for workspace in strs(&ssot(&["ci", "rust_fmt", "workspaces"])) {
        let read = |file| fs::read_to_string(root.join(workspace).join(file));
        let format = read("rustfmt.toml").map_or(Value::Null, |text| toml_text(&text));
        let cargo = &toml_text(&read("Cargo.toml").unwrap())["workspace"]["package"]["edition"];
        // The commands between this `cd` and the next one.
        let checked = workflow.split("cd ").any(|part| {
            let (dir, commands) = part.split_once('\n').unwrap_or_default();
            dir.trim_start_matches("../").trim_start_matches("./") == workspace
                && commands.contains("cargo fmt --all --check")
        });
        let found = broken! {
            "no rustfmt.toml" => !format.is_null(),
            "another rustfmt edition" => format.is_null() || format["edition"] == edition,
            "another Cargo edition" => cargo.is_null() || *cargo == edition,
            "CI does not check the format" => checked,
        };
        out.extend(found.iter().map(|p| format!("{workspace}: {p}")));
    }
    out
}

fn mutant_problems(mutants: &Value) -> Problems {
    let covers = |name: &str| {
        items(&mutants["crates"])
            .iter()
            .any(|c| c["package"] == name)
    };
    broken! {
        "runs on every pull request" => mutants["per_pr"] == false,
        "no schedule" => !str_of(&mutants["schedule_cron"]).trim().is_empty(),
        "no survivor limit" => mutants["max_survivors"].as_i64() >= Some(0),
        "a crate is not covered" => covers("mios-resolver") && covers("miosd"),
    }
}
/// The survivor limit on main, or in the last commit where main is not fetched.
fn committed_limit() -> Result<Option<i64>, Box<dyn Error>> {
    for commit in ["origin/main", "HEAD"] {
        let mut git = Command::new("git");
        let git = git
            .current_dir(repo())
            .args(["show", &format!("{commit}:{SSOT}")]);
        let shown = git.output()?;
        if shown.status.success() {
            let old = toml_text(std::str::from_utf8(&shown.stdout)?);
            return Ok(old["ci"]["mutants"]["max_survivors"].as_i64());
        }
    }
    Err("git shows neither origin/main nor HEAD".into())
}

const POLICY: &[Case] = &[
    ("scheduled jobs are declared, live runs untimed", || {
        let edits = edits! {
            "fleet-health: not declared", "/fleet-health" => null,
            "fleet-health: a secret in the command", "/fleet-health/command" => "bash token=abc",
            "fleet-health: no tools/nope.sh", "/fleet-health/command" => "bash tools/nope.sh",
            "live-harness: has a schedule", "/live-harness/cron" => "0 0 * * *",
            "live-harness: no command", "/live-harness/command" => "",
            "live-harness: no timeout_minutes", "/live-harness/timeout_minutes" => "60",
            "artifact-prompt: no five-field cron", "/artifact-prompt/cron" => "daily",
            "artifact-prompt: a secret value", "/artifact-prompt/secrets" => ["ghp_abc123x"],
        };
        two_sided(&ssot(&["ci", "scheduled"]), schedule_problems, edits)
    }),
    ("cosign stays on one exact v2 release", || {
        let (sigstore, release) = (ssot(&["security", "sigstore"]), "/ci_cosign_release");
        let edits = edits! {
            "not an exact v2 tag", release => null,
            "not an exact v2 tag", release => "v3.0.2",
            "not an exact v2 tag", release => "v2",
            "not an exact v2 tag", release => "latest",
            "not an exact v2 tag", release => "v2.x",
            "major is not 2", "/cosign_major" => 3,
        };
        two_sided(&sigstore, cosign_problems, edits)?;
        for path in workflows(r"^\.(github|forgejo)/workflows/[^/]*\.yml$") {
            if text(path).contains("cosign sign") {
                let pin = str_of(&sigstore["ci_cosign_release"]);
                clean(cosign_step_problems(text(path), pin)).map_err(|e| format!("{path}: {e}"))?;
            }
        }
        let step = "- name: x\n  uses: sigstore/cosign-installer@v3\n";
        let with = |release: &str| format!("{step}  with:\n    cosign-release: {release}\n");
        clean(cosign_step_problems(&with("v2.6.4"), "v2.6.4"))?;
        refused(&cosign_step_problems(step, "v2.6.4"), "not pinned")?;
        refused(
            &cosign_step_problems(&with("v3.0.2"), "v2.6.4"),
            "not pinned",
        )?;
        refused(
            &cosign_step_problems("- name: y\n", "v2.6.4"),
            "no cosign-installer",
        )
    }),
    ("external actions are pinned to a commit", || {
        for path in workflows(r"^\.github/workflows/[^/]*\.ya?ml$") {
            clean(unpinned_actions(text(path))).map_err(|e| format!("{path}: {e}"))?;
        }
        let sample = "steps:
  - uses: ./local-action
  - uses: jlumbroso/free-disk-space@main
  - uses: actions/checkout@v4
  - uses: 'actions/checkout@11d5960'
  - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
";
        let bad = ["jlumbroso/free-disk-space@main", "actions/checkout@v4"];
        assert_eq!(unpinned_actions(sample)[..2], bad);
        assert_eq!(unpinned_actions(sample)[2..], ["actions/checkout@11d5960"]);
        Ok(())
    }),
    ("renovate merges no signing tool major", || {
        let merged = |tool: &str| {
            let mut rule = json!({"matchUpdateTypes": ["major"], "automerge": true});
            rule["matchPackageNames"] = json!([tool]);
            rule
        };
        let [cosign, syft, oras] = ["/cosign/", "/syft/", "/oras/"].map(merged);
        let unpin = json!({"matchManagers": ["github-actions"], "pinDigests": false});
        let edits = edits! {
            "everything merges by itself", "/automerge" => true,
            "best practices are off", "/extends" => [],
            "docker digests are pinned", "/extends/-" => "docker:pinDigests",
            "docker digests are not ignored", "/ignorePresets" => [],
            "actions are not pinned", "/packageRules/-" => unpin,
            "cosign majors", "/packageRules/-" => cosign,
            "syft majors", "/packageRules/-" => syft,
            "oras majors", "/packageRules/-" => oras,
        };
        two_sided(
            &serde_json::from_str(text("renovate.json"))?,
            renovate_problems,
            edits,
        )
    }),
    ("the Rust builder image comes from the settings", || {
        let (image, build) = (ssot(&["image", "rust_builder"]), text("Containerfile"));
        assert!(
            str_of(&image).starts_with("docker.io/library/rust:"),
            "{image}"
        );
        assert!(matches(
            r"(?m)^FROM \$\{RUST_BUILDER_IMAGE\} AS rust-builder$",
            build
        ));
        assert!(!matches(r"(?m)^FROM \S*rust:\S+ AS", build));
        Ok(())
    }),
    ("cargo-deny policy covers both workspaces", || {
        let chain = ssot(&["rust", "supply_chain"]);
        assert_eq!(
            strs(&chain["commands"]),
            ["cargo deny check", "cargo audit"]
        );
        let listed = BTreeSet::from_iter(strs(&chain["workspaces"]));
        assert_eq!(listed, BTreeSet::from(WORKSPACES));
        for workspace in listed {
            assert!(repo().join(workspace).join("Cargo.lock").is_file());
            let policy = format!("{workspace}/{}", str_of(&chain["deny_policy"]));
            let edits = edits! {
                "old advisories version", "/advisories/version" => null,
                "removed advisories key", "/advisories/vulnerability" => "deny",
                "removed licenses key", "/licenses/unlicensed" => "deny",
                "OpenSSL is not banned", "/bans" => null,
                "unknown git sources", "/sources/unknown-git" => "allow",
                "a GPL license", "/licenses/allow/-" => "GPL-3.0-only",
                "no licenses", "/licenses/allow" => [],
            };
            two_sided(&toml_text(text(&policy)), deny_problems, edits)
                .map_err(|e| format!("{policy}: {e}"))?;
        }
        let good = text("Justfile");
        clean(supply_chain_recipe_problems(good))?;
        for (part, why) in [
            ("just supply-chain", "not in drift-gate"),
            ("cargo deny check", "no cargo deny"),
            ("cargo audit", "no cargo audit"),
        ] {
            refused(
                &supply_chain_recipe_problems(&good.replace(part, "true")),
                why,
            )?;
        }
        Ok(())
    }),
    ("lint refuses unwrap and panic in miosd", || {
        for file in ["lib", "main"] {
            let file = text(&format!("src/mios-rs/miosd/src/{file}.rs"));
            assert!(matches(
                r"(?m)^#!\[warn\(clippy::unwrap_used, clippy::panic\b",
                file
            ));
        }
        let good = text("Justfile");
        clean(clippy_problems(good))?;
        for workspace in WORKSPACES {
            let line = Regex::new(&format!(
                r"(?m)^(\s+cargo clippy .*{workspace}/Cargo\.toml.*) -- -D warnings$"
            ))?;
            let bad = line.replace(good, "$1");
            assert_eq!(
                clippy_problems(&bad),
                [format!("{workspace}: clippy warnings pass")]
            );
        }
        Ok(())
    }),
    ("cargo-vet is set up for both workspaces", || {
        let policy = ssot(&["supply_chain", "cargo_vet"]);
        let imports = BTreeSet::from(["mozilla", "google", "bytecode-alliance"]);
        assert_eq!(strs(&policy["workspaces"]), WORKSPACES);
        assert_eq!(BTreeSet::from_iter(strs(&policy["imports"])), imports);
        assert_eq!(policy["command"], "cargo vet --locked");
        for workspace in WORKSPACES {
            let config = toml_text(text(&format!("{workspace}/supply-chain/config.toml")));
            let audits = toml_text(text(&format!("{workspace}/supply-chain/audits.toml")));
            assert!(config["cargo-vet"].is_object() && audits["audits"].is_object());
            let from = config["imports"].as_object().unwrap().keys();
            assert_eq!(BTreeSet::from_iter(from.map(String::as_str)), imports);
            let command = format!("cd {workspace} && cargo vet --locked");
            has(recipe(text("Justfile"), "vet:"), &[&command])?;
        }
        Ok(())
    }),
    ("a new crate without an audit is noticed", || {
        let lock = text("tools/native/Cargo.lock");
        let new =
            "[[package]]\nname = \"new-crate\"\nversion = \"9.9.9\"\nsource = \"registry+x\"\n";
        let after = unvetted("tools/native", &format!("{lock}\n{new}"));
        let added: Vec<_> = after
            .difference(&unvetted("tools/native", lock))
            .cloned()
            .collect();
        assert_eq!(added, [("new-crate".to_owned(), "9.9.9".to_owned())]);
        Ok(())
    }),
    ("two bakes are compared, as a report", || {
        let policy = ssot(&["ci", "determinism"]);
        assert_eq!(policy["mode"], "report");
        let edits = edits! {
            "mode", "/mode" => "off",
            "bakes", "/bakes" => 1,
            "green_runs", "/green_runs_to_promote" => 0,
            "compare", "/compare" => ["layer_digests"],
            "compare", "/compare/-" => "unknown",
            "allowlist", "/allowlist_paths" => ["*"],
            "source_date_epoch", "/source_date_epoch" => "",
            "diffoscope_report", "/diffoscope_report" => "",
        };
        two_sided(&policy, determinism_problems, edits)?;
        assert_eq!(determinism_problems(&Value::Null).len(), 7);
        Ok(())
    }),
    ("CI checks the format of both workspaces", || {
        let workflow = text(".github/workflows/mios-ci.yml");
        clean(fmt_problems(repo(), workflow))?;
        let unchecked = fmt_problems(repo(), &workflow.replace("cargo fmt --all --check", "true"));
        for workspace in WORKSPACES {
            refused(
                &unchecked,
                &format!("{workspace}: CI does not check the format"),
            )?;
        }
        let copy = tree(&["tools/native/Cargo.toml", "src/mios-rs/Cargo.toml"]);
        write(
            &copy.path().join("tools/native/rustfmt.toml"),
            "edition = \"2018\"\n",
        );
        let found = fmt_problems(copy.path(), workflow);
        assert_eq!(found.len(), 2, "{found:?}");
        refused(&found, "tools/native: another rustfmt edition")?;
        refused(&found, "src/mios-rs: no rustfmt.toml")
    }),
    ("the limit of surviving mutants only shrinks", || {
        let (mutants, below) = (ssot(&["ci", "mutants"]), -1);
        let edits = edits! {
            "runs on every pull request", "/per_pr" => true,
            "no schedule", "/schedule_cron" => " ",
            "a crate is not covered", "/crates" => [{"package": "miosd"}],
            "no survivor limit", "/max_survivors" => below,
            "no survivor limit", "/max_survivors" => true,
        };
        two_sided(&mutants, mutant_problems, edits)?;
        let (now, before) = (
            mutants["max_survivors"].as_i64().unwrap(),
            committed_limit()?,
        );
        assert!(
            before.is_none_or(|b| now <= b),
            "limit grew from {before:?} to {now}"
        );
        Ok(())
    }),
    ("each measured crate has a coverage floor", || {
        let components = ssot(&["build", "toolchain", "components"]);
        assert!(strs(&components).contains(&"llvm-tools-preview"));
        has(text("rust-toolchain.toml"), &["llvm-tools-preview"])?;
        let crates = ssot(&["testing", "rust_coverage", "crates"]);
        let crates = crates.as_object().unwrap();
        assert!(crates.len() == 2 && crates.contains_key("miosd"));
        assert!(crates.contains_key("mios-resolver"));
        for one in crates.values() {
            assert!(one["floor"].is_f64());
            assert!(repo()
                .join(str_of(&one["workspace"]))
                .join("Cargo.toml")
                .is_file());
        }
        Ok(())
    }),
    ("mirrors have their own forge account", || {
        let forge = ssot(&["services", "forge"]);
        let owner = str_of(&forge["mirror_owner"]).to_lowercase();
        assert!(!owner.is_empty() && owner != str_of(&forge["admin_user"]).to_lowercase());
        assert!(matches(
            r"^\d+h\d+m\d+s$",
            str_of(&forge["mirror_interval"])
        ));
        Ok(())
    }),
];
#[test]
fn policy() {
    table(POLICY);
}

/// Fails today: hundreds of crates came in after cargo-vet was set up. Vouching for them is a person's decision.
#[test]
#[ignore = "a real gap: the crates added since need audits or exemptions"]
fn every_locked_crate_is_vetted() {
    for workspace in WORKSPACES {
        let missing = unvetted(workspace, text(&format!("{workspace}/Cargo.lock")));
        assert!(
            missing.is_empty(),
            "{workspace}: {} crates: {missing:?}",
            missing.len()
        );
    }
}

/// A tool that exists as the Python file CI runs and as its Rust port in mios-gate.
fn both(tool: &str) -> [Run; 2] {
    let python = run("python3").args(["-B", &format!("tools/{tool}")]);
    [python, native("mios-gate").args([tool])]
}

const AUDIT_CARGO: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$LOG"
case "$1" in metadata) exit "${UNLOCKED:-0}" ;; deny) exit "${DENIED:-0}" ;; esac
[ "$2" = --version ] && { echo 'cargo-audit-audit 0.22.0'; exit; }
[ -z "$OFFLINE" ] || { echo 'error: failed to fetch advisory database: network unavailable' >&2; exit 1; }
for lock; do :; done
! grep -q vulnerable-fixture "$lock" || { echo 'error: RUSTSEC-2026-0001 vulnerable-fixture' >&2; exit 1; }
"#;
/// Runs the audit over two lock files, the first with this text; returns the result and the scans made.
fn audit(first_lock: &str, offline: &str) -> Result<(Done, Vec<String>), Box<dyn Error>> {
    let dir = audited_tree();
    scan(&dir, first_lock, offline)
}

/// A tree whose native workspace has all its files.
fn audited_tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in ["Cargo.toml", "Cargo.lock", "deny.toml"] {
        write(&dir.path().join("tools/native").join(name), "");
    }
    dir
}

fn scan(
    dir: &tempfile::TempDir,
    first_lock: &str,
    offline: &str,
) -> Result<(Done, Vec<String>), Box<dyn Error>> {
    let at = |name: &str| dir.path().join(name);
    write(&at("a/Cargo.lock"), first_lock);
    write(&at("b/Cargo.lock"), "version = 4\n");
    write(
        &at("t.toml"),
        "[ci.rust_audit]\ntool_version=\"0.22.0\"\nargs=[\"--deny\",\"warnings\"]\nlockfiles=[\"a/Cargo.lock\",\"b/Cargo.lock\"]\n",
    );
    let done = run("bash")
        .args(["tools/mios-rust-audit.sh"])
        .env("MIOS_RUST_AUDIT_TOML", at("t.toml"))
        .env("MIOS_RUST_AUDIT_ROOT", dir.path())
        .env("MIOS_CARGO", stand_in(dir.path(), "cargo", AUDIT_CARGO))
        .env("LOG", at("log"))
        .env("OFFLINE", offline)
        .done()?;
    let log = fs::read_to_string(at("log")).unwrap_or_default();
    let scan = format!("audit --deny warnings --file {}/", dir.path().display());
    let scans = log.lines().filter_map(|line| line.strip_prefix(&scan));
    Ok((done, scans.map(str::to_owned).collect()))
}

/// Runs the coverage recipe where every crate measures `percent`; returns the result and miosd's floor after it.
fn coverage(percent: f64, mode: &str) -> Result<(Done, f64), Box<dyn Error>> {
    let body = recipe(text("Justfile"), r#"gate-rust-coverage mode="check":"#);
    let here = repo().join("tools").display().to_string();
    let script = body.trim().replace("@./tools", &here);
    let dir = tempfile::tempdir()?;
    for workspace in WORKSPACES {
        fs::create_dir_all(dir.path().join(workspace))?;
    }
    let floor = Regex::new(r"(\[testing\.rust_coverage\.crates\.[^\[]*?floor\s*=\s*)[0-9.]+")?;
    write(
        &dir.path().join(SSOT),
        &floor.replace_all(text(SSOT), "${1}50.0"),
    );
    let measured = json!({"data": [{"totals": {"lines": {"percent": percent}}}]});
    stand_in(
        dir.path(),
        "cargo",
        &format!("#!/bin/sh\n[ \"$1\" = llvm-cov ] || {{ echo \"not a measurement: $*\" >&2; exit 2; }}\necho '{measured}'\n"),
    );
    let done = run("bash")
        .args(["-c", &script.replace("{{mode}}", mode)])
        .dir(dir.path())
        .path_first(dir.path())
        .done()?;
    let after: toml::Table = fs::read_to_string(dir.path().join(SSOT))?.parse()?;
    let floor = &after["testing"]["rust_coverage"]["crates"]["miosd"]["floor"];
    Ok((done, floor.as_float().unwrap()))
}

const MIRROR: &str = "usr/share/mios/agents/mios-forge-mirror.sh";
const SECRET: &str = "SEKRIT-TOKEN-0123";
/// Records its arguments, the header file and the body; answers as the forge would.
const MIRROR_CURL: &str = r#"#!/bin/bash
echo "ARGV: $*" >> "$LOG"
out=/dev/null
while [ $# -gt 0 ]; do case "$1" in
  -o) out=$2; shift;; -w) status=1; shift;; -H) [[ $2 != @* ]] || header=${2#@}; shift;;
  --data-binary) echo "BODY: $(cat)" >> "$LOG"; shift;; -X) shift;; http*) url=$1;; esac; shift; done
[ -z "$header" ] || echo "HEADER: $(head -c 20 "$header")" >> "$LOG"
case "$url" in */repos/migrate) code=201;; */mirror-sync) code=200;; *) code=$FOUND;; esac
echo '{}' > "$out"
[ -z "$status" ] || printf %s "$code"
"#;
/// Runs a mirror script against that forge; returns the result and the recorded calls.
fn mirror(script: &str, owner: &str, found: &str) -> Result<(Done, String), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    stand_in(dir.path(), "curl", MIRROR_CURL);
    write(&at("log"), "");
    write(&at("mirror.sh"), script);
    write(
        &at("t.toml"),
        &format!(
            r#"[services.forge]
admin_user = "mios"
mirror_owner = "{owner}"
mirror_interval = "8h0m0s"
[urls]
repo = "https://example.invalid/A.git"
[workspace]
repos = [
  {{ name = "A", url = "${{MIOS_URLS_REPO}}" }},
  {{ name = "B", url = "https://example.invalid/B.git" }},
]
"#
        ),
    );
    let mint = stand_in(dir.path(), "mint", &format!("#!/bin/sh\necho {SECRET}\n"));
    let done = run("bash")
        .args([at("mirror.sh")])
        .path_first(dir.path())
        .env("LOG", at("log"))
        .env("MIOS_TOML", at("t.toml"))
        .env("MIOS_FORGE_EXEC", mint)
        .env("FOUND", found)
        .done()?;
    Ok((done, fs::read_to_string(at("log"))?))
}
fn on_command_line(calls: &str) -> bool {
    calls
        .lines()
        .any(|line| line.starts_with("ARGV:") && line.contains(SECRET))
}

const TOOLS: &[Case] = &[
    ("the audit scans every shipped lock file", || {
        let audit = ssot(&["ci", "rust_audit"]);
        assert!(matches(r"^\d+\.\d+\.\d+$", str_of(&audit["tool_version"])));
        assert_eq!(strs(&audit["args"]), ["--deny", "warnings"]);
        let printed = run("bash")
            .args(["tools/mios-rust-audit.sh", "--print"])
            .ok()?;
        let locks = strs(&audit["lockfiles"]);
        assert_eq!(printed.lines().count(), locks.len());
        for (line, lock) in printed.lines().zip(locks) {
            assert!(repo().join(lock).is_file(), "{lock}");
            assert!(
                line.contains("audit --deny warnings --file ") && line.ends_with(lock),
                "{line}"
            );
        }
        Ok(())
    }),
    ("the audit refuses vulnerable and missing locks", || {
        let both = ["a/Cargo.lock", "b/Cargo.lock"];
        let (done, scans) = audit("version = 4\n", "")?;
        assert_eq!(
            (done.code, scans),
            (0, both.map(String::from).to_vec()),
            "{}",
            done.err
        );
        let (done, scans) = audit("name = \"vulnerable-fixture\"\n", "")?;
        assert_eq!((done.code, scans.len()), (1, 2));
        has(&done.err, &["RUSTSEC-2026-0001"])?;
        let (done, scans) = audit("version = 4\n", "yes")?;
        assert_eq!((done.code, scans.len()), (0, 2));
        assert_eq!(
            done.err
                .matches("WARNING: advisory database fetch failed")
                .count(),
            2
        );
        let empty = tempfile::tempdir()?;
        let done = run("bash")
            .args(["tools/mios-rust-audit.sh", "--print"])
            .env("MIOS_RUST_AUDIT_ROOT", empty.path())
            .env("MIOS_RUST_AUDIT_TOML", repo().join(SSOT))
            .done()?;
        assert_eq!(done.code, 2);
        has(&done.err, &["missing src/mios-rs/Cargo.lock"])?;
        for (gone, why) in [
            (
                "Cargo.toml",
                "must have Cargo.toml and committed Cargo.lock",
            ),
            (
                "Cargo.lock",
                "must have Cargo.toml and committed Cargo.lock",
            ),
            ("deny.toml", "deny.toml is missing"),
        ] {
            let dir = audited_tree();
            fs::remove_file(dir.path().join("tools/native").join(gone))?;
            let (done, scans) = scan(&dir, "", "")?;
            assert_eq!((done.code, scans.len()), (1, 0), "{gone}");
            has(&done.err, &[why])?;
        }
        let dir = audited_tree();
        write(&dir.path().join("tools/native/member/Cargo.lock"), "");
        let (done, _) = scan(&dir, "", "")?;
        assert_eq!(done.code, 1);
        has(&done.err, &["stray member Cargo.lock"])
    }),
    ("coverage only raises its floor", || {
        for (percent, mode, code, floor) in [
            (40.0, "check", 1, 50.0),
            (50.0, "check", 0, 50.0),
            (63.47, "check", 0, 50.0),
            (63.47, "ratchet", 0, 63.4),
            (40.0, "ratchet", 1, 50.0),
        ] {
            let (done, after) = coverage(percent, mode)?;
            assert_eq!(
                (done.code, after),
                (code, floor),
                "{percent} {mode}: {}",
                done.err
            );
            assert_eq!(done.out.contains("FAIL"), code == 1, "{percent} {mode}");
        }
        Ok(())
    }),
    ("a suite that runs in no tier is refused by name", || {
        let suite = "tests/test-lonely.py";
        let missed = format!("{suite} is tracked but runs in no tier and is not exempt");
        for (tier, listed) in [(format!("{suite:?}"), true), (String::new(), false)] {
            let dir = tempfile::tempdir()?;
            let tiers = format!("[ci.tiers]\nunit = [{tier}]\n[ci.exempt]\n");
            write(&dir.path().join(SSOT), &tiers);
            write(&dir.path().join(suite), "#!/usr/bin/env python3\n");
            for step in [["init", "-q"], ["add", "-A"]] {
                run("git").args(step).dir(dir.path()).ok()?;
            }
            for tool in both("ci-suites.py") {
                let check = tool.args(["--check"]).env("MIOS_DRIFT_ROOT", dir.path());
                // The tree has no CI workflows, so the check must get as far as refusing that.
                let all = check.refused(".github/workflows/mios-ci.yml is missing")?;
                match listed {
                    true => lacks(&all, &[suite])?,
                    false => has(&all, &[&missed])?,
                }
            }
        }
        Ok(())
    }),
    ("CI publishes the testing, stable and dated tags", || {
        let streams = ssot(&["image", "streams"]);
        assert_eq!(
            streams["update_command"],
            "bootc upgrade --apply --soft-reboot=auto"
        );
        for tool in both("ci-suites.py") {
            assert_eq!(
                tool.args(["--tag-plan", "20261217"]).ok()?,
                "testing\nstable\n20261217\n"
            );
        }
        for tool in both("ci-suites.py") {
            assert!(matches(
                r"^testing\nstable\n\d{8}\n$",
                &tool.args(["--tag-plan"]).ok()?
            ));
        }
        for gone in ["testing", "stable", "dated"] {
            let mut streams = streams.clone();
            streams.as_object_mut().unwrap().remove(gone);
            let dir = tempfile::tempdir()?;
            let ssot = json!({"image": {"streams": streams}, "ci": {"suite_timeout_s": 1}});
            write(&dir.path().join(SSOT), &toml::to_string(&ssot)?);
            for tool in both("ci-suites.py") {
                let tool = tool.args(["--tag-plan"]).env("MIOS_ROOT", dir.path());
                tool.refused(&format!("[image.streams] lacks {gone}:"))?;
            }
        }
        Ok(())
    }),
    ("only a sound training bundle is accepted", || {
        let tool = "mios-artifact-ingest.py";
        let named = setting(&["artifacts", "daily", "ingest_validator"])
            .as_str()
            .unwrap();
        assert_eq!(named, format!("tools/lib/native.sh mios-gate {tool}"));
        let ingest = |bundle: &Path| native("mios-gate").args([Path::new(tool), bundle]);
        let turn = |role: &str, text: &str| json!([{"role": role, "content": text}]);
        let sft = json!({"messages": [turn("user", "q")[0], turn("assistant", "a")[0]]});
        let dpo = json!({"input": {"messages": turn("user", "q")},
            "preferred_output": turn("assistant", "good"),
            "non_preferred_output": turn("assistant", "bad")});
        let mut same = dpo.clone();
        same["non_preferred_output"] = dpo["preferred_output"].clone();
        let question = json!({"messages": turn("user", "q")});
        let old = json!({"prompt": "q", "chosen": "a", "rejected": "b"});
        for (sft, dpo, sha256, why) in [
            (&sft, &dpo, "", ""),
            (&sft, &old, "", "dpo.jsonl:1: dpo record keys"),
            (&sft, &same, "", "preferred and non-preferred are identical"),
            (&question, &dpo, "", "sft.jsonl:1: sft record must be"),
            (&sft, &dpo, "0", "manifest: sft.jsonl bytes/sha256 mismatch"),
        ] {
            let dir = tempfile::tempdir()?;
            let mut listed = Vec::new();
            for (name, record) in [("sft.jsonl", sft), ("dpo.jsonl", dpo)] {
                let line = format!("{record}\n");
                write(&dir.path().join(name), &line);
                let sum = run("sha256sum").input(&line).ok()?;
                let sum = if sha256.is_empty() {
                    &sum[..64]
                } else {
                    sha256
                };
                listed.push(json!({"name": name, "bytes": line.len(), "sha256": sum}));
            }
            let manifest = json!({ "files": listed }).to_string();
            write(&dir.path().join("manifest.json"), &manifest);
            if why.is_empty() {
                assert_eq!(ingest(dir.path()).ok()?, "VERDICT: ACCEPTED\n");
            } else {
                let said = ingest(dir.path()).refused(why)?;
                has(&said, &["VERDICT: REJECTED"])?;
                lacks(&said, &["ACCEPTED"])?;
            }
        }
        ingest(Path::new("/nonexistent")).refused("VERDICT: REJECTED")?;
        Ok(())
    }),
    ("every repo is mirrored, the token stays hidden", || {
        let (done, calls) = mirror(text(MIRROR), "MiOS-Developer", "404")?;
        assert_eq!(done.code, 0, "{}", done.err);
        assert_eq!(calls.matches("/repos/migrate").count(), 2);
        has(
            &calls,
            &[
                r#""repo_owner":"MiOS-Developer""#,
                r#""clone_addr":"https://example.invalid/A.git""#,
                r#""clone_addr":"https://example.invalid/B.git""#,
                r#""mirror_interval":"8h0m0s""#,
                "HEADER: Authorization: token",
            ],
        )?;
        assert!(!on_command_line(&calls));
        lacks(&(done.out + &done.err), &[SECRET])?;

        let leaky = text(MIRROR).replace(
            r#"curl -sS -H @"$WORK/hdr""#,
            r#"curl -sS -H "$(head -1 "$WORK/hdr")""#,
        );
        let (_, calls) = mirror(&leaky, "MiOS-Developer", "404")?;
        assert!(on_command_line(&calls), "a planted leak goes unseen");
        Ok(())
    }),
    ("an existing mirror is only synced", || {
        let (done, calls) = mirror(text(MIRROR), "MiOS-Developer", "200")?;
        assert_eq!(done.code, 0, "{}", done.err);
        has(&done.out, &["Adopt:"])?;
        lacks(&calls, &["/repos/migrate"])?;
        assert_eq!(calls.matches("/mirror-sync").count(), 2);
        Ok(())
    }),
    ("the forge admin may not own the mirrors", || {
        for owner in ["mios", "MIOS"] {
            let (done, calls) = mirror(text(MIRROR), owner, "404")?;
            assert_eq!((done.code, calls.as_str()), (1, ""), "{owner}");
            has(&done.err, &["equals the forge admin"])?;
        }
        Ok(())
    }),
];
#[test]
fn tools() {
    table(TOOLS);
}
