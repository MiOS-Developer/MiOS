// AI-hint: Typed runtime projections for the operator-owned dotfiles registry.

pub mod apply;
pub mod chrony_ptp;
pub mod diagnostic;
pub mod gate;
pub mod json_merge;
pub mod merge;
pub mod project;
pub mod registry;
pub mod template;

pub mod cmd;

// Compiled facade over the dotfiles engine (task 2009). Strangler seam: every
// verb execs the engine with inherited stdio, so stdout/stderr/exit are the
// engine's own, byte for byte. Ported slices replace one verb at a time
// without changing this caller contract.

use std::path::PathBuf;
use std::process::Command;

pub const VERBS: [&str; 5] = ["render", "check", "capture", "apply", "diff"];
pub const ENGINE_ENV: &str = "MIOS_DOTFILES_ENGINE";
const ENGINE_REL: &str = "usr/libexec/mios/mios-dotfiles-render";

/// Argv handed to the engine for one verb (verb first, then names, then flags).
pub fn engine_args(verb: &str, names: &[String], dry_run: bool) -> miette::Result<Vec<String>> {
    if !VERBS.contains(&verb) {
        return Err(miette::miette!(
            "unknown dotfiles verb {verb:?} (expected one of {})",
            VERBS.join("|")
        ));
    }
    if dry_run && verb != "apply" {
        return Err(miette::miette!("--dry-run only applies to the apply verb"));
    }
    let mut args = vec![verb.to_string()];
    args.extend(names.iter().cloned());
    if dry_run {
        args.push("--dry-run".to_string());
    }
    Ok(args)
}

/// Engine path: `$MIOS_DOTFILES_ENGINE`, else `<root>/usr/libexec/...` for the
/// first root (cwd, then `/`) that holds it.
pub fn engine_path() -> miette::Result<PathBuf> {
    if let Some(p) = std::env::var_os(ENGINE_ENV) {
        return Ok(PathBuf::from(p));
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    roots.push(PathBuf::from("/"));
    roots
        .into_iter()
        .map(|r| r.join(ENGINE_REL))
        .find(|p| p.is_file())
        .ok_or_else(|| miette::miette!("dotfiles engine {ENGINE_REL} not found (set {ENGINE_ENV})"))
}

/// Run one verb through the engine; returns the engine's exit code.
pub fn run(verb: &str, names: &[String], dry_run: bool) -> miette::Result<i32> {
    let args = engine_args(verb, names, dry_run)?;
    let engine = engine_path()?;
    let status = Command::new(&engine)
        .args(&args)
        .status()
        .map_err(|e| miette::miette!("cannot exec {}: {e}", engine.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return Ok(128 + sig);
        }
    }
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod facade_tests {
    use super::*;

    #[test]
    fn facade_builds_engine_args_and_forwards_the_exit_code() {
        let btop = ["btop".to_string()];
        for (verb, names, dry_run, want) in [
            (
                "apply",
                &btop[..],
                true,
                Some(&["apply", "btop", "--dry-run"][..]),
            ),
            ("check", &[], false, Some(&["check"])),
            ("bogus", &[], false, None),
            ("render", &[], true, None),
        ] {
            let got = engine_args(verb, names, dry_run).ok();
            let want = want.map(|args| args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
            assert_eq!(got, want, "{verb}, dry run {dry_run}");
        }
        std::env::set_var(ENGINE_ENV, "/bin/false");
        assert_eq!(run("check", &[], false).unwrap(), 1, "child exit code");
    }
}
