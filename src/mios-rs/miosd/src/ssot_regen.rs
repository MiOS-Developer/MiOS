// AI-hint: `miosd ssot-regen` runs every mios.toml-derived generator, names each failure and exits non-zero if any failed (replaces the swallowed-exit-code bash orchestration)
// AI-related: usr/libexec/mios/mios-ssot-regen, usr/libexec/mios/mios-ai-manifest-gen, usr/libexec/mios/mios-ai-capabilities-gen, tools/lib/native.sh
//! Sequences the SSOT projection generators with the env they need and
//! aggregates their exit statuses. A missing generator counts as a failure.

use std::path::{Path, PathBuf};
use std::process::Command;

/// One generator invocation: label, program, args, and whether the program is
/// a script that must exist on disk (missing => failure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub program: PathBuf,
    pub args: Vec<String>,
}

/// Env the generators read, derived from the root (same four the bash exported).
pub fn env_for(root: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("MIOS_TOML", root.join("usr/share/mios/mios.toml")),
        ("MIOS_AGENT_PIPE_DIR", root.join("usr/lib/mios/agent-pipe")),
        (
            "MIOS_VERB_MANIFEST",
            root.join("usr/share/mios/ai/v1/tools.generated.json"),
        ),
        (
            "MIOS_CAPS_OUT",
            root.join("usr/share/mios/ai/v1/capabilities.generated.json"),
        ),
    ]
}

fn find_mios_gen(root: &Path) -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join("mios-gen");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let dbg = root.join("tools/native/target/debug/mios-gen");
    dbg.is_file().then_some(dbg)
}

const OWN_TOOLS: [&str; 2] = ["mios-ai-manifest-gen", "mios-ai-capabilities-gen"];

/// The ordered generator list. `mios_gen` is None when the binary is unavailable.
pub fn plan(root: &Path, mios_gen: Option<PathBuf>) -> Vec<Step> {
    // These two are compiled into miosd, so this program runs them itself.
    let mut steps: Vec<Step> = OWN_TOOLS
        .iter()
        .map(|tool| Step {
            label: (*tool).into(),
            program: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/miosd")),
            args: vec!["run".into(), (*tool).into()],
        })
        .collect();
    for index in ["roadmap-index", "gate-index"] {
        steps.push(Step {
            label: format!("mios-gen {index}"),
            program: mios_gen
                .clone()
                .unwrap_or_else(|| PathBuf::from("mios-gen")),
            args: vec![
                index.into(),
                "--root".into(),
                root.to_string_lossy().into_owned(),
            ],
        });
    }
    steps.push(Step {
        label: "mios-dup-report".into(),
        program: root.join("tools/lib/native.sh"),
        args: vec!["mios-gate".into(), "mios-dup-report".into()],
    });
    steps
}

/// Run every step (never short-circuit); return the labels that failed.
pub fn execute(root: &Path, steps: &[Step], mios_gen_found: bool) -> Vec<String> {
    let env = env_for(root);
    let mut failed = Vec::new();
    for step in steps {
        let is_gen = step.label.starts_with("mios-gen");
        let script_missing = step.program.extension().is_some_and(|e| e == "sh")
            && !step.program.is_file()
            || OWN_TOOLS.contains(&step.label.as_str())
                && root
                    .join("usr/libexec/mios")
                    .join(&step.label)
                    .symlink_metadata()
                    .is_err();
        if (is_gen && !mios_gen_found) || script_missing {
            eprintln!("[ssot-regen] ERROR: {} is unavailable", step.label);
            failed.push(step.label.clone());
            continue;
        }
        eprintln!("[ssot-regen] run {}", step.label);
        let mut cmd = Command::new(&step.program);
        cmd.args(&step.args);
        for (k, v) in &env {
            cmd.env(k, v);
        }
        match cmd.status() {
            Ok(s) if s.success() => {}
            Ok(s) => {
                eprintln!("[ssot-regen] ERROR: {} failed with {s}", step.label);
                failed.push(step.label.clone());
            }
            Err(e) => {
                eprintln!("[ssot-regen] ERROR: {} could not start: {e}", step.label);
                failed.push(step.label.clone());
            }
        }
    }
    failed
}

pub fn resolve_root(arg: Option<PathBuf>) -> PathBuf {
    arg.or_else(|| std::env::var_os("MIOS_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/"))
}

pub fn run(root: Option<PathBuf>) -> Result<(), String> {
    let root = resolve_root(root);
    let gen = find_mios_gen(&root);
    let steps = plan(&root, gen.clone());
    let failed = execute(&root, &steps, gen.is_some());
    if failed.is_empty() {
        println!("[ssot-regen] all derived surfaces regenerated and in sync with SSOT");
        Ok(())
    } else {
        Err(format!("FAILED generators: {}", failed.join(" ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_order_and_env() {
        let root = Path::new("/r");
        let labels: Vec<_> = plan(root, Some("/b/mios-gen".into()))
            .into_iter()
            .map(|s| s.label)
            .collect();
        assert_eq!(
            labels,
            [
                "mios-ai-manifest-gen",
                "mios-ai-capabilities-gen",
                "mios-gen roadmap-index",
                "mios-gen gate-index",
                "mios-dup-report"
            ]
        );
        assert_eq!(env_for(root).len(), 4);
    }

    #[test]
    fn missing_generators_fail_without_short_circuit() {
        let td = tempfile::tempdir().unwrap();
        let steps = plan(td.path(), None);
        assert_eq!(execute(td.path(), &steps, false).len(), 5);
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_step_is_named_and_the_rest_still_run_with_the_env() {
        let td = tempfile::tempdir().unwrap();
        let log = td.path().join("log");
        let step = |label: &str, code: u8| Step {
            label: label.into(),
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!("echo {label} $MIOS_TOML >> {}; exit {code}", log.display()),
            ],
        };
        let steps = [
            step("a", 0),
            step("mios-gen b", 4),
            step("c", 3),
            step("d", 0),
        ];
        assert_eq!(execute(td.path(), &steps, true), ["mios-gen b", "c"]);
        let ran = std::fs::read_to_string(&log).unwrap();
        assert_eq!(ran.lines().count(), 4);
        assert!(ran.lines().all(|l| l.ends_with("usr/share/mios/mios.toml")));
    }
}
